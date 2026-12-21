//! 一个 Run 独占的执行上下文：运行定义、运行期间累积的事实、当前轮和内部控制。

pub(super) mod stop;
mod turn;

use self::{
    stop::StopState,
    turn::{TurnContext, TurnDecision},
};

use agent_runtime_contracts::execution_and_scheduling::*;
use core_contracts::TurnId;
use std::sync::{Arc, LazyLock, Mutex};

/// 中止之后结算写入（补写的工具结果和终止说明）的总时限，从第一次结算写入开始计时。
pub(in crate::v2::loop_runtime) const SETTLEMENT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(3);

/// 扩展可读取执行事实、调整本轮工作数据；阶段计数与终态由引擎维护。
pub struct LoopContext {
    /// 本次 Run 的固定输入：五级身份、原始 prompt、共享实例上下文、取消令牌和限额。
    pub(in crate::v2::loop_runtime) input: LoopInput,
    /// 扩展覆盖后的输入；没有被覆盖时为空，此时沿用 `input.prompt`。
    pub(in crate::v2::loop_runtime) prompt_override: Option<Prompt>,
    /// 运行期间累积的事实：用量、已结算轮次、错误和续推裁决。
    pub(in crate::v2::loop_runtime) progress: LoopProgress,
    /// 当前轮的工作区；未开轮或已结算时为空。
    pub(in crate::v2::loop_runtime) turn: Option<TurnContext>,
    /// 与句柄共享的停止状态和取消信号。
    pub(in crate::v2::loop_runtime) control: LoopControl,
    /// 事件作用域、结算进度和报告来源，不向扩展暴露。
    pub(in crate::v2::loop_runtime) internal: LoopInternal,
    /// 监听器在上一轮结束时请求写入、还没有写入会话的轮间通知正文。
    ///
    /// 下一个 Turn 开启时取出并写入；没有下一个 Turn 时随运行结束丢弃。
    pub(in crate::v2::loop_runtime) pending_notice: Option<String>,
    /// Waterfall 监听器使用的实例快照、停止请求和共享数据。
    pub payload: LoopPayload,
}

/// 运行期间累积的事实。只追加已经发生的事，不保存结果、停止原因和回复正文。
#[derive(Default)]
pub(in crate::v2::loop_runtime) struct LoopProgress {
    /// 累计用量及其完整性。
    pub(in crate::v2::loop_runtime) usage: Usage,
    /// 已结算轮次的小结，按执行顺序排列。
    pub(in crate::v2::loop_runtime) turns: Vec<TurnSummary>,
    /// 运行期间发生的错误。
    pub(in crate::v2::loop_runtime) errors: Vec<LoopError>,
    /// 各轮结束后的续推裁决，下标与 `turns` 对应；该轮没有作出裁决时为空。
    decisions: Vec<Option<TurnDecision>>,
}

/// Run 级用量：已确认的数值，以及有多少请求没有报告用量。
#[derive(Default)]
pub(in crate::v2::loop_runtime) struct Usage {
    /// 已确认的用量。
    pub(in crate::v2::loop_runtime) known: UsageSummary,
    /// 已提交但没有报告用量的模型请求数。
    pub(in crate::v2::loop_runtime) unknown_requests: u32,
}

/// 与句柄共享的运行控制：停止仲裁和取消信号。
pub(in crate::v2::loop_runtime) struct LoopControl {
    /// 停止状态。句柄在运行任务之外登记中断，引擎登记停止、失败和重试记录。
    pub(in crate::v2::loop_runtime) stop: Arc<Mutex<StopState>>,
    /// 取消信号。句柄受理中止时触发，等待中的模型请求和工具调用随之结束。
    pub(in crate::v2::loop_runtime) cancellation: core_contracts::CancellationToken,
}

/// Loop 内部管理数据：结算进度和生成报告所需的来源。
pub(in crate::v2::loop_runtime) struct LoopInternal {
    /// 取消后结算写入的进度。
    pub(in crate::v2::loop_runtime) settlement: SettlementState,
    /// 本次运行的输入写入会话后得到的消息标识（会话消息的 `uuid`）；输入没有写入时为空。
    ///
    /// 它随运行报告交出去，监听器用它从会话里定位这次 Run 的消息。
    pub(in crate::v2::loop_runtime) first_message_id: Option<String>,
    /// 写入或恢复结果无法证明时禁止将该会话重新交给调度器。
    pub(in crate::v2::loop_runtime) input_uncertain: bool,
    /// The launcher grants one execution attempt through the dispatch boundary.
    pub(in crate::v2::loop_runtime) recovery_attempt: Option<u64>,
    /// 审批恢复后等待本轮执行的工具调用。
    pub(in crate::v2::loop_runtime) resumed_call:
        Option<crate::v2::loop_runtime::tools::batch::ToolCall>,
    /// 本次工具调用与审批服务共享的状态。
    pub(in crate::v2::loop_runtime) approval:
        Option<core_runtime_services::recovery::ApprovalBridge>,
    /// 是否已将本轮交给其他宿主继续执行。
    pub(in crate::v2::loop_runtime) handed_off: bool,
    /// 最近一个已结算轮次的助手文字回复；该轮没有文字回复时为空。
    pub(in crate::v2::loop_runtime) last_reply: Option<String>,
}

/// 中止后的结算写入进度。
pub(in crate::v2::loop_runtime) struct SettlementState {
    /// 结算写入的截止时刻；第一次结算写入时确定，之后的写入共用它。
    pub(in crate::v2::loop_runtime) deadline: Option<std::time::Instant>,
    /// 终止说明是否已经尝试写入会话。同一次运行最多写一条：轮次结算处写过（或写入失败）之后，
    /// 运行结束前的补写不再重复。
    pub(in crate::v2::loop_runtime) interruption_notice_written: bool,
}

/// 供未开轮时 `current_turn()` 返回的空小结。
static EMPTY_TURN_SUMMARY: LazyLock<TurnSummary> = LazyLock::new(TurnSummary::default);

impl LoopContext {
    /// 为一次运行创建上下文；停止状态由句柄提供，句柄和引擎共享同一个对象。
    pub(in crate::v2::loop_runtime) fn new(
        input: LoopInput,
        stop: Arc<Mutex<StopState>>,
        cancellation: core_contracts::CancellationToken,
    ) -> Self {
        let payload = LoopPayload {
            agent_context: input.agent_context.clone(),
            ..Default::default()
        };
        Self {
            input,
            prompt_override: None,
            progress: LoopProgress::default(),
            turn: None,
            control: LoopControl { stop, cancellation },
            internal: LoopInternal {
                settlement: SettlementState {
                    deadline: None,
                    interruption_notice_written: false,
                },
                first_message_id: None,
                input_uncertain: false,
                recovery_attempt: None,
                resumed_call: None,
                approval: None,
                handed_off: false,
                last_reply: None,
            },
            pending_notice: None,
            payload,
        }
    }

    /// 为测试创建一个使用独立停止状态的上下文，限额随输入给出。
    #[cfg(test)]
    pub(in crate::v2::loop_runtime) fn for_test(input: LoopInput) -> Self {
        let cancellation = input.cancellation.clone();
        Self::new(input, Arc::new(Mutex::new(StopState::new())), cancellation)
    }

    /// 本次运行实际使用的输入：扩展覆盖后的输入，没有被覆盖时是原始输入。
    pub fn prompt(&self) -> &Prompt {
        self.prompt_override.as_ref().unwrap_or(&self.input.prompt)
    }

    /// 设置本次运行实际使用的用户输入；原始 LoopInput.prompt 保持不变。
    pub(in crate::v2::loop_runtime) fn set_prompt(&mut self, prompt: Prompt) {
        self.prompt_override = Some(prompt);
    }

    /// 标识本次运行，供监听器关联资源和审计信息。
    pub fn session_id(&self) -> &core_contracts::SessionId {
        &self.input.session_id
    }

    /// 本次接管的主提交编号。
    pub fn submission_id(&self) -> &SubmissionId {
        &self.input.submission_id
    }

    /// 当前执行编号。
    pub fn run_id(&self) -> &RunId {
        &self.input.run_id
    }

    /// 读取实例创建时确定的身份、模型及工具策略。
    pub fn agent_context(&self) -> &AgentContext {
        &self.input.agent_context
    }

    /// 同步检查本 Run 是否已经收到取消信号。
    pub fn is_cancelled(&self) -> bool {
        self.control.cancellation.is_cancelled()
    }

    /// 等待 Run 收到取消信号。
    pub async fn cancelled(&self) {
        self.control.cancellation.cancelled().await;
    }

    /// 读取截至当前阶段归集的 Run 用量。
    pub fn usage(&self) -> &UsageSummary {
        &self.progress.usage.known
    }

    /// 读取本次运行所有轮次共享的预算配置。限额随输入给出，这里不再单独保存一份。
    pub fn limits(&self) -> &LoopLimits {
        &self.input.limits
    }

    /// 返回已登记的首个停止原因；被中断时它不代表运行的最终结果。
    pub fn stop_reason(&self) -> Option<StopReason> {
        self.control.stop.lock().unwrap().stop_reason().cloned()
    }

    /// 返回本次运行共享的停止状态对象；测试用它直接设置停止状态。
    #[cfg(test)]
    pub(in crate::v2::loop_runtime) fn stop_state(&self) -> Arc<Mutex<StopState>> {
        Arc::clone(&self.control.stop)
    }

    /// 返回是否不能再执行后续阶段或开启下一轮。
    ///
    /// 除了停止状态，还要看取消信号：句柄受理中止时两者一起触发，但运行开始前
    /// 由 Runtime 直接触发的取消只经过取消信号。
    pub(in crate::v2::loop_runtime) fn blocked(&self) -> bool {
        self.is_cancelled() || self.control.stop.lock().unwrap().blocked()
    }

    /// 查看当前 Turn 的提交事实、用量、阶段与错误。
    ///
    /// 未开轮时返回一份空的小结，与结算后释放当前轮之前的读取结果一致。
    pub fn current_turn(&self) -> &TurnSummary {
        self.turn
            .as_ref()
            .map(|turn| &turn.summary)
            .unwrap_or(&EMPTY_TURN_SUMMARY)
    }

    /// 返回引擎内部使用的当前轮工作区；未开轮或已结算时为空。
    pub(in crate::v2::loop_runtime) fn open_turn_context(&self) -> Option<&TurnContext> {
        self.turn.as_ref()
    }

    /// 返回当前轮的摘要。调用方保证此时已经开轮。
    pub(in crate::v2::loop_runtime) fn turn(&self) -> &TurnContext {
        self.turn
            .as_ref()
            .expect("the current turn is open at this phase")
    }

    /// 可变地返回当前轮的摘要。调用方保证此时已经开轮。
    pub(in crate::v2::loop_runtime) fn turn_mut(&mut self) -> &mut TurnContext {
        self.turn
            .as_mut()
            .expect("the current turn is open at this phase")
    }

    /// 返回本轮的最后一个错误；本轮没有出错时为空。
    pub(in crate::v2::loop_runtime) fn turn_error(&self) -> Option<&LoopError> {
        self.turn.as_ref()?.summary.errors.last()
    }

    /// 本轮模型返回的工具调用名称，按模型给出的顺序排列；未开轮时为空。
    pub fn tool_calls(&self) -> Vec<String> {
        self.turn
            .as_ref()
            .map(|turn| {
                turn.tools
                    .calls
                    .iter()
                    .map(|call| call.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 本轮每个工具调用的结果，按模型给出的顺序排列；还有调用没有结果时为空。
    pub fn tool_results(&self) -> Option<Vec<ToolResult>> {
        self.turn
            .as_ref()?
            .tools
            .results()
            .map(|results| results.into_iter().cloned().collect())
    }

    /// 获取按时间排列的续推决策及对应的实际启动情况。
    pub fn continuation_history(&self) -> Vec<ContinuationRecord> {
        self.progress.continuation_history()
    }

    /// 构造生命周期 waterfall 的载荷：保留回写通道，并投影当前轮的回复和工具调用。
    pub(in crate::v2::loop_runtime) fn lifecycle_payload(&self) -> LoopPayload {
        self.payload_with_turn_data()
    }

    /// 构造阶段 waterfall 的载荷：保留回写通道，并投影当前轮的工具调用。
    pub(in crate::v2::loop_runtime) fn phase_payload(&self) -> LoopPayload {
        self.payload_with_turn_data()
    }

    /// 复制 waterfall 载荷并填入当前轮事实，保持既有监听器可读取。
    fn payload_with_turn_data(&self) -> LoopPayload {
        let mut payload = self.payload.clone();
        if let Some(turn) = self.turn.as_ref() {
            payload.turn.model_response = turn
                .llm
                .outcome
                .as_ref()
                .map(|outcome| outcome.text())
                .unwrap_or_default();
            payload.turn.tool_calls = turn
                .tools
                .calls
                .iter()
                .map(|call| call.name.clone())
                .collect();
            if let Some(results) = turn.tools.results() {
                payload.turn.tool_results = results.into_iter().cloned().collect();
            }
        }
        payload
    }

    /// 获取已结束 Turn 的审计摘要。
    pub fn turns(&self) -> &[TurnSummary] {
        &self.progress.turns
    }

    /// 由扩展请求在下一控制检查处停止，并保留提出原因。
    pub fn request_stop(&mut self, reason: impl Into<String>) {
        self.stop(StopReason::Requested(reason.into()));
    }

    /// 向停止状态登记一个停止原因；已有停止原因时保留先登记的那个。
    pub(in crate::v2::loop_runtime) fn stop(&mut self, reason: StopReason) {
        self.control.stop.lock().unwrap().stop(reason);
    }

    /// 登记运行失败：本轮出错且不再重试。
    pub(in crate::v2::loop_runtime) fn fail(&mut self) {
        self.control.stop.lock().unwrap().fail();
    }

    /// 返回是否收到过外部中断。
    pub(in crate::v2::loop_runtime) fn interrupted(&self) -> bool {
        self.control.stop.lock().unwrap().interrupted()
    }

    /// 按停止状态得出本次运行的结果。
    pub(in crate::v2::loop_runtime) fn outcome(&self) -> LoopOutcome {
        self.control.stop.lock().unwrap().outcome()
    }

    /// 返回结算写入剩余的时间；运行没有被取消时返回 `None`，写入不受时限约束。
    ///
    /// 时限从第一次结算写入开始计时，之后的写入共用同一个截止时刻；超过之后返回零。
    pub(in crate::v2::loop_runtime) fn settle_budget(&mut self) -> Option<std::time::Duration> {
        if !self.is_cancelled() {
            return None;
        }
        let deadline = *self
            .internal
            .settlement
            .deadline
            .get_or_insert_with(|| std::time::Instant::now() + SETTLEMENT_TIMEOUT);
        Some(deadline.saturating_duration_since(std::time::Instant::now()))
    }

    /// 检查是否允许开启下一轮；达到轮数或续推次数上限时登记对应的停止原因。
    pub(in crate::v2::loop_runtime) fn allow_turn(&mut self) -> bool {
        let n = self.turns().len();
        let reason = if self
            .limits()
            .max_turns
            .is_some_and(|limit| n >= limit as usize)
        {
            Some(StopReason::MaxTurns)
        } else if self
            .limits()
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

    /// 采纳 Waterfall 返回的 payload；其中携带的 prompt 成为本次运行之后使用的输入。
    ///
    /// 覆盖只影响之后的读取：已经写入会话的消息和已经装配的请求不会被改写。原始输入
    /// 保留在 `input.prompt`。覆盖被取走后不再保留，后续 Waterfall 不会再次看到它。
    pub(in crate::v2::loop_runtime) fn adopt_payload(&mut self, mut payload: LoopPayload) {
        if let Some(prompt) = payload.prompt.take() {
            self.prompt_override = Some(prompt);
        }
        self.payload = payload;
    }

    /// 开启一轮：建立本轮工作区，并把上一轮裁决的启动标记置位。
    pub(in crate::v2::loop_runtime) fn open_turn(&mut self) {
        let index = self.turns().len();
        self.progress
            .mark_next_turn_started(index.saturating_sub(1));
        self.payload.turn = LoopTurn::default();
        self.turn = Some(TurnContext {
            summary: TurnSummary {
                turn_id: TurnId::new(format!("{}/{}", self.input.run_id, index + 1)),
                ..Default::default()
            },
            ..Default::default()
        });
    }

    /// 归档当前轮的小结。本轮工作区保留到续推裁决记录完毕，由 [Self::release_turn] 释放。
    pub(in crate::v2::loop_runtime) fn archive_turn(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let summary = turn.summary.clone();
        // 没有正文时不沿用更早轮次的回复，与原实现的取舍一致。
        self.internal.last_reply = turn
            .llm
            .outcome
            .as_ref()
            .map(|outcome| outcome.text())
            .filter(|text| !text.is_empty());
        self.progress.archive_turn(summary);
    }

    /// 本轮结算并记录续推裁决后释放工作区。
    pub(in crate::v2::loop_runtime) fn release_turn(&mut self) {
        self.turn = None;
        self.payload.turn = LoopTurn::default();
    }

    /// 记录一条错误；属于某一轮时同时记到该轮的小结上。
    pub(in crate::v2::loop_runtime) fn record_error(
        &mut self,
        phase: ErrorPhase,
        reason: LoopErrorReason,
        message: String,
    ) {
        let turn_id = self
            .turn
            .as_ref()
            .filter(|_| !matches!(phase, ErrorPhase::LoopStart | ErrorPhase::LoopEnd))
            .map(|turn| turn.summary.turn_id.clone());
        let error = LoopError {
            turn_id,
            phase,
            reason,
            message,
            retryable: matches!(
                reason,
                LoopErrorReason::ContextLimitExceeded | LoopErrorReason::Transient
            ),
        };
        if error.turn_id.is_some() && phase != ErrorPhase::Continuation {
            self.turn_mut().summary.errors.push(error.clone());
        }
        self.progress.errors.push(error);
    }

    /// 只记到运行记录的一条错误，不归到任何一轮上。
    ///
    /// 轮间通知写入失败时使用：写入发生在两个 Turn 之间，归到新开启的 Turn 上会让它
    /// 被当成本轮出错，运行因此失败。通知丢失不影响模型的工作，运行照常进行。
    pub(in crate::v2::loop_runtime) fn record_run_error(
        &mut self,
        phase: ErrorPhase,
        reason: LoopErrorReason,
        message: String,
    ) {
        self.progress.errors.push(LoopError {
            turn_id: None,
            phase,
            reason,
            message,
            retryable: false,
        });
    }

    /// 累加一次模型调用报告的用量，本轮和整次运行各记一份。
    pub(in crate::v2::loop_runtime) fn add_usage(&mut self, usage: &UsageSummary) {
        self.progress.record_llm_usage(Some(usage));
        let turn = self.turn_mut();
        turn.summary.usage.prompt_tokens = turn
            .summary
            .usage
            .prompt_tokens
            .saturating_add(usage.prompt_tokens);
        turn.summary.usage.completion_tokens = turn
            .summary
            .usage
            .completion_tokens
            .saturating_add(usage.completion_tokens);
    }

    /// 记录模型请求的提交和用量。`submitted` 表示请求已经发出，失败也可能已提交。
    ///
    /// 用量未知的请求计入 `unknown_requests`；它只增不减，预算检查据此拒绝后续请求。
    pub(in crate::v2::loop_runtime) fn record_model_usage(
        &mut self,
        submitted: bool,
        usage: Option<&UsageSummary>,
    ) {
        let turn = self.turn_mut();
        turn.summary.model_submitted = submitted;
        if submitted {
            turn.summary.usage.model_requests = 1;
            self.progress.record_llm_submitted();
        }
        if let Some(usage) = usage {
            self.add_usage(usage);
        } else if submitted {
            self.progress.record_llm_usage(None);
        }
    }

    /// 检查 token 预算；用量未知或达到上限时登记对应的停止原因。
    ///
    /// 用量未知是模型请求没有报告用量造成的。本轮出错时它不作为停止原因登记，
    /// 否则会把一次失败的运行报告成预算停止；是否允许重试由 settle_turn_by_continuation 判断。
    pub(in crate::v2::loop_runtime) fn check_model_budget(&mut self) {
        let unknown = self.progress.usage.unknown_requests > 0;
        let usage = self.progress.usage.known.clone();
        if unknown {
            // 没有明确错误时登记预算停止；已有错误时由轮次结算保留失败分类，
            // 是否重试交由续推扩展决定。
            if self.turn_error().is_none() && self.progress.errors.is_empty() {
                self.stop(StopReason::UnknownUsage);
            }
        } else if self
            .limits()
            .max_tokens
            .is_some_and(|n| usage.prompt_tokens.saturating_add(usage.completion_tokens) >= n)
        {
            self.stop(StopReason::MaxTokens);
        }
    }

    /// 结算时检查全部预算：模型 token 和工具调用数。
    pub(in crate::v2::loop_runtime) fn check_final_budget(&mut self) {
        self.check_model_budget();
        let tool_calls = self.progress.usage.known.tool_calls;
        if self
            .limits()
            .max_tool_calls
            .is_some_and(|limit| tool_calls >= limit)
        {
            self.stop(StopReason::MaxToolCalls);
        }
    }

    /// 记录本轮结算后的续推裁决。
    pub(in crate::v2::loop_runtime) fn record_decision(&mut self, next: Continuation) {
        let index = self.turns().len().saturating_sub(1);
        self.progress.record_decision(
            index,
            TurnDecision {
                source: next.source,
                reason: next.reason,
                requested: next.is_continue,
                started_next_turn: false,
            },
        );
    }

    /// 生成对外报告：运行记录加上停止状态和报告来源。
    pub(in crate::v2::loop_runtime) fn build_report(&self) -> LoopReport {
        let state = self.control.stop.lock().unwrap();
        let outcome = state.outcome();
        let mut report = LoopReport::completed(
            self.input.runtime_id.clone(),
            self.input.session_id.clone(),
            self.input.agent_instance_id.clone(),
            self.input.submission_id.clone(),
            self.input.run_id.clone(),
        );
        report.outcome = outcome;
        report.stop_reason = state.stop_reason().cloned();
        report.usage = self.progress.usage.known.clone();
        report.turns = self.progress.turns.clone();
        report.errors = self.progress.errors.clone();
        report.continuation_history = self.progress.continuation_history();
        if report.outcome == LoopOutcome::Completed {
            report.reply = self.internal.last_reply.clone();
        }
        report.first_message_id = self.internal.first_message_id.clone();
        if self.internal.input_uncertain {
            report.cleanup.safe_to_release = false;
        }
        report
    }
}

impl LoopProgress {
    /// 模型请求提交时调用：请求数加一。
    fn record_llm_submitted(&mut self) {
        self.usage.known.model_requests = self.usage.known.model_requests.saturating_add(1);
    }

    /// 模型调用结束时调用：累加报告的用量；没有报告用量时，未知用量的请求数加一。
    fn record_llm_usage(&mut self, usage: Option<&UsageSummary>) {
        match usage {
            Some(usage) => {
                self.usage.known.prompt_tokens = self
                    .usage
                    .known
                    .prompt_tokens
                    .saturating_add(usage.prompt_tokens);
                self.usage.known.completion_tokens = self
                    .usage
                    .known
                    .completion_tokens
                    .saturating_add(usage.completion_tokens);
            }
            None => self.usage.unknown_requests = self.usage.unknown_requests.saturating_add(1),
        }
    }

    /// 记录本轮提交的工具调用数。
    pub(in crate::v2::loop_runtime) fn record_tool_calls(&mut self, count: u32) {
        self.usage.known.tool_calls = self.usage.known.tool_calls.saturating_add(count);
    }

    /// 结算一轮：小结归档，并为它建立空的裁决槽位。
    fn archive_turn(&mut self, summary: TurnSummary) {
        self.decisions.push(None);
        self.turns.push(summary);
    }

    /// 记录某一轮的续推裁决。
    fn record_decision(&mut self, index: usize, decision: TurnDecision) {
        if let Some(slot) = self.decisions.get_mut(index) {
            *slot = Some(decision);
        }
    }

    /// 下一轮实际开启后，把上一轮裁决的启动标记置位。
    fn mark_next_turn_started(&mut self, index: usize) {
        if let Some(Some(decision)) = self.decisions.get_mut(index) {
            decision.started_next_turn = true;
        }
    }

    /// 按时间顺序返回续推决策记录，供对外报告使用。
    pub(in crate::v2::loop_runtime) fn continuation_history(&self) -> Vec<ContinuationRecord> {
        self.decisions
            .iter()
            .zip(&self.turns)
            .filter_map(|(decision, summary)| {
                decision.as_ref().map(|decision| ContinuationRecord {
                    turn_id: summary.turn_id.clone(),
                    started_next_turn: decision.started_next_turn,
                    reason: decision.reason.clone(),
                    source: decision.source.clone(),
                    is_continue: decision.requested,
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/context.rs"]
mod context_tests;
