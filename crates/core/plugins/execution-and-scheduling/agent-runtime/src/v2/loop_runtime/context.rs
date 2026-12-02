//! 一个 Run 独占的执行上下文，保存当前轮工作数据、历史、预算和清理监听器。

use super::CleanupListener;
use core_contracts::{TurnId, execution_and_scheduling::*};
use std::{collections::BTreeMap, sync::Arc};
use tokio::time::Instant;

/// 扩展可读取执行事实、调整本轮工作数据；阶段计数与终态由引擎维护。
pub struct LoopContext {
    pub(super) input: LoopInput,
    pub(super) report: LoopReport,
    pub(super) current: TurnSummary,
    pub(super) recoverable: bool,
    pub(super) fatal: bool,
    pub(super) cleanup: Vec<Arc<dyn CleanupListener>>,
    pub(super) limits: LoopLimits,
    pub(super) deadline: Option<Instant>,
    pub(super) usage_unknown: bool,
    pub(super) history: Vec<TurnData>,
    /// 当前轮的消息、模型回复和工具结果，Turn 结束后移入本 Run 的历史。
    pub data: TurnData,
    /// 同一 Run 内供多个扩展共享的键值数据。
    pub extras: BTreeMap<String, String>,
}
impl LoopContext {
    pub(super) fn new(input: LoopInput, limits: LoopLimits) -> Self {
        let report = LoopReport::completed(
            input.runtime_id.clone(),
            input.session_id.clone(),
            input.agent_instance_id.clone(),
            input.submission_id.clone(),
            input.run_id.clone(),
        );
        let deadline = limits
            .max_duration
            .and_then(|duration| Instant::now().checked_add(duration));
        Self {
            input,
            report,
            limits,
            deadline,
            history: Vec::new(),
            data: Default::default(),
            current: Default::default(),
            extras: Default::default(),
            fatal: false,
            recoverable: false,
            cleanup: Vec::new(),
            usage_unknown: false,
        }
    }
    /// 获取本次提交的原始输入，续推 Turn 继续关联该输入。
    pub fn prompt(&self) -> &Prompt {
        &self.input.prompt
    }
    /// 标识本次运行，供监听器关联资源和审计信息。
    pub fn run_id(&self) -> &RunId {
        &self.input.run_id
    }
    /// 读取实例创建时确定的身份、模型及工具策略。
    pub fn agent_context(&self) -> &AgentContext {
        &self.input.agent_context
    }
    /// 同步检查本 Run 是否已经收到取消信号。
    pub fn is_cancelled(&self) -> bool {
        self.input.cancellation.is_cancelled()
    }
    /// 等待显式取消或时限触发，中断正在等待的扩展操作。
    pub async fn cancelled(&self) {
        self.input.cancellation.cancelled().await;
    }
    /// 读取截至当前阶段归集的 Run 用量。
    pub fn usage(&self) -> &UsageSummary {
        &self.report.usage
    }
    /// 读取本次运行所有轮次共享的预算配置。
    pub fn limits(&self) -> &LoopLimits {
        &self.limits
    }
    /// 获取按时间排列的续推决策及对应的实际启动情况。
    pub fn continuation_history(&self) -> &[ContinuationRecord] {
        &self.report.continuation_history
    }
    /// 读取本 Run 此前已结算轮次的消息与工具输出。
    pub fn history(&self) -> &[TurnData] {
        &self.history
    }
    /// 返回已记录的首个停止原因，供后续阶段沿用。
    pub fn stop_reason(&self) -> Option<&StopReason> {
        self.report.stop_reason.as_ref()
    }
    pub(super) fn skip_reason(&self) -> SkipReason {
        if let Some(reason) = &self.report.stop_reason {
            SkipReason::Stopped(reason.clone())
        } else if self.input.cancellation.is_cancelled() {
            SkipReason::Cancelled
        } else {
            SkipReason::PriorError(
                self.current
                    .errors
                    .last()
                    .expect("phase blocked by an error")
                    .reason,
            )
        }
    }
    /// 获取已结束 Turn 的审计摘要。
    pub fn turns(&self) -> &[TurnSummary] {
        &self.report.turns
    }
    /// 查看当前 Turn 的提交事实、用量、阶段与错误。
    pub fn current_turn(&self) -> &TurnSummary {
        &self.current
    }
    /// 登记本 Run 取消时必须等待的清理操作。
    pub fn register_cleanup(&mut self, listener: Arc<dyn CleanupListener>) {
        self.cleanup.push(listener)
    }
    /// 由扩展请求在下一控制检查处停止，并保留提出原因。
    pub fn request_stop(&mut self, reason: impl Into<String>) {
        self.stop(StopReason::Requested(reason.into()))
    }
    pub(super) fn record_cleanup(&mut self, report: CleanupReport) {
        self.report.errors.extend(report.errors.iter().cloned());
        self.report.cleanup = report;
    }
    pub(super) fn stop(&mut self, reason: StopReason) {
        self.report.stop_reason.get_or_insert(reason);
    }
    pub(super) fn stopped(&mut self) -> bool {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.stop(StopReason::MaxDuration);
            self.input.cancellation.cancel();
        }
        self.input.cancellation.is_cancelled() || self.report.stop_reason.is_some()
    }
    pub(super) fn allow_turn(&mut self) -> bool {
        let n = self.turns().len();
        let reason = if self
            .limits
            .max_turns
            .is_some_and(|limit| n >= limit as usize)
        {
            Some(StopReason::MaxTurns)
        } else if self
            .limits
            .max_continuations
            .is_some_and(|limit| n > limit as usize)
        {
            Some(StopReason::MaxContinuations)
        } else {
            None
        };
        if let Some(reason) = reason {
            self.stop(reason);
        }
        if n > 0 {
            self.check_model_budget();
        }
        !self.stopped()
    }
    pub(super) fn open_turn(&mut self) {
        self.data = TurnData::default();
        self.current = TurnSummary {
            turn_id: TurnId::new(format!("{}/{}", self.input.run_id, self.turns().len() + 1)),
            ..Default::default()
        };
        self.recoverable = false;
        if let Some(last) = self.report.continuation_history.last_mut() {
            last.started_next_turn = true;
        }
    }
    pub(super) fn record_error(
        &mut self,
        phase: ErrorPhase,
        reason: LoopErrorReason,
        message: String,
    ) {
        let error = LoopError {
            turn_id: (!matches!(
                phase,
                ErrorPhase::LoopStart | ErrorPhase::LoopEnd | ErrorPhase::Cleanup
            ) && !self.current.turn_id.is_empty())
            .then(|| self.current.turn_id.clone()),
            phase,
            reason,
            message,
            retryable: matches!(
                reason,
                LoopErrorReason::ContextLimitExceeded | LoopErrorReason::Transient
            ),
        };
        if error.turn_id.is_some() && phase != ErrorPhase::Continuation {
            self.current.errors.push(error.clone());
        }
        self.report.errors.push(error);
    }
    pub(super) fn add_usage(&mut self, usage: &UsageSummary) {
        for sum in [&mut self.current.usage, &mut self.report.usage] {
            sum.prompt_tokens = sum.prompt_tokens.saturating_add(usage.prompt_tokens);
            sum.completion_tokens = sum
                .completion_tokens
                .saturating_add(usage.completion_tokens);
        }
    }
    pub(super) fn record_model_usage(&mut self, submitted: bool, usage: Option<&UsageSummary>) {
        self.current.model_submitted = submitted;
        if submitted {
            self.current.usage.model_requests = 1;
            self.report.usage.model_requests = self.report.usage.model_requests.saturating_add(1);
            self.usage_unknown |= usage.is_none();
        }
        if let Some(usage) = usage {
            self.add_usage(usage);
        }
    }
    pub(super) fn check_model_budget(&mut self) {
        let usage = &self.report.usage;
        if self.usage_unknown {
            self.stop(StopReason::UnknownUsage);
        } else if self
            .limits
            .max_tokens
            .is_some_and(|n| usage.prompt_tokens.saturating_add(usage.completion_tokens) >= n)
        {
            self.stop(StopReason::MaxTokens);
        }
    }
    pub(super) fn check_final_budget(&mut self) {
        self.check_model_budget();
        if self
            .limits
            .max_tool_calls
            .is_some_and(|limit| self.report.usage.tool_calls >= limit)
        {
            self.stop(StopReason::MaxToolCalls);
        }
        self.stopped();
    }
    pub(super) fn record_continuation(&mut self, next: Continuation) {
        self.report.continuation_history.push(ContinuationRecord {
            turn_id: self.current.turn_id.clone(),
            source: next.source,
            reason: next.reason,
            is_continue: next.is_continue,
            started_next_turn: false,
        });
    }
}
