//! 一个 Run 独占的执行上下文，保存当前轮工作数据、历史、预算和清理监听器。

use super::CleanupListener;
use agent_runtime_contracts::execution_and_scheduling::*;
use core_contracts::TurnId;
use model_access_contracts::inference::{AdapterCall, AdapterMessage, ContentBlock};
use std::sync::Arc;
use tokio::time::Instant;

/// 扩展可读取执行事实、调整本轮工作数据；阶段计数与终态由引擎维护。
pub struct LoopContext {
    /// 本次 Run 的固定输入：五级身份、prompt、共享实例上下文及独立取消令牌。
    pub(super) input: LoopInput,
    /// 正在累积的终态报告；outcome、用量、错误、续推记录和清理结果都汇总于此。
    pub(super) report: LoopReport,
    /// 当前未结算 Turn 的摘要，结算后克隆进 report.turns。
    pub(super) current: TurnSummary,
    /// 本轮遇到可恢复错误（上下文超限、瞬时故障），允许扩展续推重试；
    /// 若最终没有扩展续推，结算时升级为 fatal。
    pub(super) recoverable: bool,
    /// 遇到不可恢复错误；后续阶段与续推停止，但已开启的 Turn 仍走完 TurnEnd 与 Finalize。
    pub(super) fatal: bool,
    /// 扩展登记的清理监听器；取消或 Run 结束时统一等待，结果写入 report.cleanup。
    pub(super) cleanup: Vec<Arc<dyn CleanupListener>>,
    /// 本次 Run 的预算配置；轮数、token 与工具调用计数按 Run 独立累计。
    pub(super) limits: LoopLimits,
    /// 按 max_duration 算出的绝对时限；到达时触发协作取消并记录 MaxDuration。
    pub(super) deadline: Option<Instant>,
    /// 模型请求已提交但未报告用量，预算无法准确判断时拒绝后续请求。
    pub(super) usage_unknown: bool,
    /// 已结算轮次的消息、模型回复和工具结果，供后续 Turn 装配上下文。
    pub(super) history: Vec<LoopTurn>,
    pub(super) request: Option<AdapterCall>,
    pub(super) model_history: Vec<AdapterMessage>,
    pub(super) model_content: Vec<ContentBlock>,
    pub(super) tool_calls: Vec<ContentBlock>,
    /// 交给扩展读写的数据：本轮工作数据 `turn` 与跨轮共享的扩展数据 `extras`。
    /// 契约类型定义在 `core-contracts`，Waterfall 各边界的监听方都拿到它。
    pub payload: LoopPayload,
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
            request: None,
            model_history: Vec::new(),
            model_content: Vec::new(),
            tool_calls: Vec::new(),
            payload: Default::default(),
            current: Default::default(),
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
    pub fn history(&self) -> &[LoopTurn] {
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
        self.payload.turn = LoopTurn::default();
        self.request = None;
        self.model_content.clear();
        self.tool_calls.clear();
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
