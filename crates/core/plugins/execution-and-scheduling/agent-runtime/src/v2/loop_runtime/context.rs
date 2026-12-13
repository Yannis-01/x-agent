//! 一个 Run 独占的执行上下文，保存当前轮工作数据、历史和预算。

use super::StopState;
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::TurnId;
use model_access_contracts::inference::{AdapterCall, ContentBlock};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// 中止之后结算写入（补写的工具结果和终止说明）的总时限，从第一次结算写入开始计时。
pub(super) const SETTLEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// 本轮摘要及阶段之间传递的内部数据。
#[derive(Default)]
pub(super) struct CurrentTurn {
    pub(super) summary: TurnSummary,
    pub(super) request: Option<AdapterCall>,
    pub(super) model_content: Vec<ContentBlock>,
    pub(super) tool_calls: Vec<ContentBlock>,
    /// 本轮每个工具调用对应的模型回复内容块的位置；工具调用事件用它定位内容块。
    pub(super) tool_blocks: BTreeMap<String, ev::BlockLocation>,
}

/// 扩展可读取执行事实、调整本轮工作数据；阶段计数与终态由引擎维护。
pub struct LoopContext {
    /// 本次 Run 的会话级事件作用域；没有宿主事件上下文时为空。每轮开始时由它派生本轮作用域。
    pub(super) session_event_scope: Option<core_runtime_services::event_scopes::EventScopeBinding>,
    /// 当前轮的事件作用域，由会话作用域派生；本轮的公开事件继承它发布。
    pub(super) public_event_scope: Option<core_runtime_services::event_scopes::EventScopeBinding>,
    /// 当前轮作用域的租约；开启下一轮时被替换，随之关闭上一轮的作用域。
    turn_event_scope: Option<super::public_events::ScopeLease>,
    /// 本次 Run 的固定输入：五级身份、prompt、共享实例上下文及独立取消令牌。
    pub(super) input: LoopInput,
    /// 正在累积的终态报告；outcome、用量、错误和续推记录都汇总于此。
    pub(super) report: LoopReport,
    /// 本轮的摘要和阶段之间传递的工作数据：已提交的模型请求、模型回复内容、工具调用及其内容块位置。
    /// 每轮开始时重置；Finalize 把其中的摘要写入报告。
    pub(super) current_turn: CurrentTurn,
    /// 本次运行的停止状态；句柄登记中断，引擎登记停止、失败和重试记录。
    pub(super) stop: Arc<Mutex<StopState>>,
    /// 本次 Run 的预算配置；轮数、token 与工具调用计数按 Run 独立累计。
    pub(super) limits: LoopLimits,
    /// 模型请求已提交但未报告用量，预算无法准确判断时拒绝后续请求。
    pub(super) usage_unknown: bool,
    /// 最近一个已结算轮次的助手文字回复；该轮没有文字回复时为空。
    pub(super) latest_assistant_message: Option<String>,
    /// 本次运行的输入写入会话后得到的消息标识（会话消息的 `uuid`）；输入没有写入时为空。
    ///
    /// 它随运行报告交出去，监听器用它从会话里定位这次 Run 的消息。
    pub(super) first_message_id: Option<String>,
    /// A journaled run must retain the same execution permit up to dispatch.
    pub(super) recovery_attempt: Option<u64>,
    pub(super) handed_off: bool,
    /// 终止说明是否已经尝试写入会话。同一次运行最多写一条：轮次结算处写过（或写入失败）之后，
    /// 运行结束前的补写不再重复。
    pub(super) interruption_notice_written: bool,
    /// 监听器在上一轮结束时请求写入、还没有写入会话的轮间通知正文。
    ///
    /// 下一个 Turn 开启时取出并写入；没有下一个 Turn 时随运行结束丢弃。
    pub(super) pending_notice: Option<String>,
    /// Waterfall 监听器使用的实例快照、停止请求和工作数据。
    pub payload: LoopPayload,
    /// 中止后结算写入的截止时刻；第一次结算写入时确定，之后的写入共用它。
    settle_deadline: Option<std::time::Instant>,
}
impl LoopContext {
    /// 为一次运行创建上下文；停止状态由句柄提供，句柄和引擎共享同一个对象。
    pub(super) fn new(input: LoopInput, limits: LoopLimits, stop: Arc<Mutex<StopState>>) -> Self {
        let report = LoopReport::completed(
            input.runtime_id.clone(),
            input.session_id.clone(),
            input.agent_instance_id.clone(),
            input.submission_id.clone(),
            input.run_id.clone(),
        );
        let payload = LoopPayload {
            agent_context: input.agent_context.clone(),
            ..Default::default()
        };
        Self {
            session_event_scope: None,
            public_event_scope: None,
            turn_event_scope: None,
            input,
            report,
            limits,
            latest_assistant_message: None,
            first_message_id: None,
            recovery_attempt: None,
            handed_off: false,
            interruption_notice_written: false,
            pending_notice: None,
            payload,
            settle_deadline: None,
            current_turn: CurrentTurn::default(),
            stop,
            usage_unknown: false,
        }
    }
    /// 为测试创建一个使用独立停止状态的上下文。
    #[cfg(test)]
    pub(super) fn for_test(input: LoopInput, limits: LoopLimits) -> Self {
        Self::new(input, limits, Arc::new(Mutex::new(StopState::new())))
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
    /// 读取本次 Run 的会话/代理继承树；未登记或旧快照没有该字段时为空。
    ///
    /// 树在一次 Run 内不变：`AgentContext` 在 Run 开始时现拼，结构事实由此固定。
    pub fn inheritance_tree(&self) -> Option<&InheritanceTree> {
        self.input.agent_context.inheritance_tree.as_ref()
    }
    /// 同步检查本 Run 是否已经收到取消信号。
    pub fn is_cancelled(&self) -> bool {
        self.input.cancellation.is_cancelled()
    }
    /// 等待 Run 收到取消信号。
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
    /// 返回已登记的首个停止原因；被中断时它不代表运行的最终结果。
    pub fn stop_reason(&self) -> Option<StopReason> {
        self.stop.lock().unwrap().stop_reason().cloned()
    }
    /// 返回本次运行共享的停止状态对象；测试用它直接设置停止状态。
    #[cfg(test)]
    pub(super) fn stop_state(&self) -> Arc<Mutex<StopState>> {
        Arc::clone(&self.stop)
    }
    /// 返回是否不能再执行后续阶段或开启下一轮。
    ///
    /// 除了停止状态，还要看取消令牌：句柄创建之前由 Runtime 直接触发的取消
    /// 不会经过停止状态对象。
    pub(super) fn blocked(&self) -> bool {
        self.input.cancellation.is_cancelled() || self.stop.lock().unwrap().blocked()
    }
    /// 返回本轮的最后一个错误；本轮没有出错时为空。
    pub(super) fn turn_error(&self) -> Option<&LoopError> {
        self.current_turn.summary.errors.last()
    }
    /// 获取已结束 Turn 的审计摘要。
    pub fn turns(&self) -> &[TurnSummary] {
        &self.report.turns
    }
    /// 查看当前 Turn 的提交事实、用量、阶段与错误。
    pub fn current_turn(&self) -> &TurnSummary {
        &self.current_turn.summary
    }
    /// 由扩展请求在下一控制检查处停止，并保留提出原因。
    pub fn request_stop(&mut self, reason: impl Into<String>) {
        self.stop(StopReason::Requested(reason.into()))
    }
    /// 向停止状态登记一个停止原因；已有停止原因时保留先登记的那个。
    pub(super) fn stop(&mut self, reason: StopReason) {
        self.stop.lock().unwrap().stop(reason);
    }
    /// 返回结算写入剩余的时间；运行没有被取消时返回 `None`，写入不受时限约束。
    ///
    /// 时限从第一次结算写入开始计时，之后的写入共用同一个截止时刻；超过之后返回零。
    pub(super) fn settle_budget(&mut self) -> Option<std::time::Duration> {
        if !self.is_cancelled() {
            return None;
        }
        let deadline = *self
            .settle_deadline
            .get_or_insert_with(|| std::time::Instant::now() + SETTLEMENT_TIMEOUT);
        Some(deadline.saturating_duration_since(std::time::Instant::now()))
    }
    /// 检查是否允许开启下一轮；达到轮数或续推次数上限时登记对应的停止原因。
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
        !self.blocked()
    }
    /// 采纳 Waterfall 返回的 payload；其中携带的 prompt 覆盖立即替换本次 Run 的输入。
    ///
    /// 覆盖只影响之后的读取：已经写入会话的消息和已经装配的请求不会被改写。覆盖被取走后
    /// 不再保留，后续 Waterfall 不会再次看到它。
    pub(super) fn adopt_payload(&mut self, mut payload: LoopPayload) {
        if let Some(prompt) = payload.prompt.take() {
            self.input.prompt = prompt;
        }
        self.payload = payload;
    }
    pub(super) fn open_turn(&mut self) {
        self.payload.turn = LoopTurn::default();
        self.current_turn = CurrentTurn {
            summary: TurnSummary {
                turn_id: TurnId::new(format!("{}/{}", self.input.run_id, self.turns().len() + 1)),
                ..Default::default()
            },
            ..Default::default()
        };
        if let Some(last) = self.report.continuation_history.last_mut() {
            last.started_next_turn = true;
        }
        if let Some(session) = &self.session_event_scope {
            let turn = session.turn(
                self.current_turn.summary.turn_id.to_string(),
                self.input.run_id.to_string(),
            );
            self.public_event_scope = Some(turn.agent(self.input.agent_instance_id.to_string()));
            self.turn_event_scope = Some(super::public_events::ScopeLease(turn));
        }
    }
    /// 结算后清空本轮工作数据，只留下本轮的助手文字回复。
    pub(super) fn close_turn(&mut self) {
        let turn = std::mem::take(&mut self.payload.turn);
        self.latest_assistant_message =
            (!turn.model_response.is_empty()).then_some(turn.model_response);
    }
    pub(super) fn record_error(
        &mut self,
        phase: ErrorPhase,
        reason: LoopErrorReason,
        message: String,
    ) {
        let error = LoopError {
            turn_id: (!matches!(phase, ErrorPhase::LoopStart | ErrorPhase::LoopEnd)
                && !self.current_turn.summary.turn_id.is_empty())
            .then(|| self.current_turn.summary.turn_id.clone()),
            phase,
            reason,
            message,
            retryable: matches!(
                reason,
                LoopErrorReason::ContextLimitExceeded | LoopErrorReason::Transient
            ),
        };
        if error.turn_id.is_some() && phase != ErrorPhase::Continuation {
            self.current_turn.summary.errors.push(error.clone());
        }
        self.report.errors.push(error);
    }
    /// 只记到运行报告的一条错误，不归到当前 Turn 上。
    ///
    /// 轮间通知写入失败时使用：写入发生在两个 Turn 之间，此时新的 Turn 已经开启；
    /// 归到新 Turn 上会让它被当成本轮出错，运行因此失败。通知丢失不影响模型的工作，运行照常进行。
    pub(super) fn record_run_error(
        &mut self,
        phase: ErrorPhase,
        reason: LoopErrorReason,
        message: String,
    ) {
        self.report.errors.push(LoopError {
            turn_id: None,
            phase,
            reason,
            message,
            retryable: false,
        });
    }
    pub(super) fn add_usage(&mut self, usage: &UsageSummary) {
        for sum in [&mut self.current_turn.summary.usage, &mut self.report.usage] {
            sum.prompt_tokens = sum.prompt_tokens.saturating_add(usage.prompt_tokens);
            sum.completion_tokens = sum
                .completion_tokens
                .saturating_add(usage.completion_tokens);
        }
    }
    pub(super) fn record_model_usage(&mut self, submitted: bool, usage: Option<&UsageSummary>) {
        self.current_turn.summary.model_submitted = submitted;
        if submitted {
            self.current_turn.summary.usage.model_requests = 1;
            self.report.usage.model_requests = self.report.usage.model_requests.saturating_add(1);
            self.usage_unknown |= usage.is_none();
        }
        if let Some(usage) = usage {
            self.add_usage(usage);
        }
    }
    /// 检查 token 预算；用量未知或达到上限时登记对应的停止原因。
    ///
    /// 用量未知是模型请求没有报告用量造成的。本轮出错时它不作为停止原因登记，
    /// 否则会把一次失败的运行报告成预算停止；是否允许重试由 decide_after_ask 判断。
    pub(super) fn check_model_budget(&mut self) {
        let usage = &self.report.usage;
        if self.usage_unknown {
            if self.current_turn.summary.errors.is_empty() {
                self.stop(StopReason::UnknownUsage);
            }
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
    }
    pub(super) fn record_continuation(&mut self, next: Continuation) {
        self.report.continuation_history.push(ContinuationRecord {
            turn_id: self.current_turn.summary.turn_id.clone(),
            source: next.source,
            reason: next.reason,
            is_continue: next.is_continue,
            started_next_turn: false,
        });
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/context.rs"]
mod context_tests;
