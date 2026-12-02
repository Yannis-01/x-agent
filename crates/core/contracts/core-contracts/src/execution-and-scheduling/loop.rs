//! 单 Run 的执行、观测和结算契约，供 worker 与 Loop 引擎共同使用。

use super::ids::{AgentInstanceId, RunId, RuntimeId, SubmissionId};
use super::{LoopInput, ToolResult};
use crate::SessionId;
use serde::{Deserialize, Serialize};

/// 句柄的瞬时执行状态；Run 的终态由 `LoopReport::outcome` 保存。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopStatus {
    #[default]
    Idle,
    Running,
    Interrupting,
    Completed,
    Stopped,
    Failed,
}

/// 同一 Run 某一时刻的状态及已开启的 Turn 数。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopSnapshot {
    pub run_id: RunId,
    pub status: LoopStatus,
    pub turn_count: u32,
}

/// 句柄对本次取消请求的答复，清理完成后才能取得最终报告。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
pub enum AbortResult {
    #[default]
    Accepted,
    AlreadyCompleted,
    AlreadyStopping,
    Rejected,
}

/// 已知的模型请求、输入输出 token 和工具调用计数，按 Run 累加。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    /// 按实际提交计数，提交后失败的模型请求也计入。
    pub model_requests: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// 按发给工具服务的调用槽位计数，包括无法正常完成的项。
    pub tool_calls: u32,
}

/// 一个已开启 Turn 的结算记录，失败或中断时仍保留已提交工作。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub turn_id: crate::TurnId,
    /// 本轮结算后无错误、未触发停止时为真。
    pub succeeded: bool,
    /// 仅本轮归集的用量；整次运行的合计在 LoopReport 中。
    pub usage: UsageSummary,
    /// 模型适配器报告请求实际发出后为真，失败也可能已提交。
    pub model_submitted: bool,
    /// 本轮交给工具适配器的调用槽位数，含执行失败的槽位。
    pub tools_submitted: u32,
    /// 所有 Finalize 钩子均正常完成时为真。
    pub finalize_complete: bool,
    /// 按三个业务阶段的先后顺序记录，未执行阶段也留有原因。
    #[serde(default)]
    pub phases: Vec<PhaseRecord>,
    pub stop_reason: Option<StopReason>,
    pub errors: Vec<LoopError>,
}

/// 记录扩展的续推决定，以及引擎最终是否实际开启下一轮。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContinuationRecord {
    pub turn_id: crate::TurnId,
    /// 仅在下一轮通过预算与取消检查、实际开启后置位。
    pub started_next_turn: bool,
    pub reason: String,
    /// 首个提出续推的扩展标识，便于追溯原因。
    pub source: String,
    /// 扩展链提出的续推意愿，最终是否执行另见 started_next_turn。
    pub is_continue: bool,
}

/// 归集同一 Run 全部清理监听器的结果，供实例决定能否执行队列中的下一项。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CleanupReport {
    /// 已等待所有相关监听器退出，即使其中某些返回错误。
    pub completed: bool,
    /// 清理确认资源可释放。调用方还须检查 completed 与 errors。
    pub safe_to_release: bool,
    pub errors: Vec<LoopError>,
}

/// 区分自然完成、预算或主动停止、外部中断和执行失败。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
pub enum LoopOutcome {
    #[default]
    Completed,
    Stopped,
    Interrupted,
    Failed,
}

/// Loop 的唯一终态报告，通过运行时、会话、代次、提交和 Run 标识校验归属。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopReport {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    /// 成功结束时最后一轮模型交付的回复正文。
    #[serde(default)]
    pub reply: Option<String>,
    pub stop_reason: Option<StopReason>,
    /// 按实际执行顺序保存的已结算轮次。
    pub turns: Vec<TurnSummary>,
    pub usage: UsageSummary,
    pub errors: Vec<LoopError>,
    /// TurnEnd 后实际评估过的续推决策。
    pub continuation_history: Vec<ContinuationRecord>,
    pub cleanup: CleanupReport,
}
impl LoopReport {
    /// 以传入的身份构造没有待清理资源的成功报告。
    pub fn completed(
        runtime_id: RuntimeId,
        session_id: SessionId,
        agent_instance_id: AgentInstanceId,
        submission_id: SubmissionId,
        run_id: RunId,
    ) -> Self {
        Self {
            runtime_id,
            session_id,
            agent_instance_id,
            submission_id,
            run_id,
            outcome: LoopOutcome::Completed,
            cleanup: CleanupReport {
                completed: true,
                safe_to_release: true,
                errors: Vec::new(),
            },
            ..Self::default()
        }
    }
}

/// 一个 Run 绑定一个句柄，执行期间允许并发观察与取消。
pub trait LoopHandle: Send + Sync {
    /// 驱动该句柄一次，返回前完成必要的 Turn 结算与清理。
    fn run(&self) -> impl std::future::Future<Output = LoopReport> + Send;
    /// 返回创建句柄时绑定的 Run 标识。
    fn run_id(&self) -> &RunId;
    /// 读取句柄当前状态，适用于执行中的查询。
    fn status(&self) -> LoopStatus;
    /// 同时读取身份、状态和轮数，未统计轮数的实现默认返回零。
    fn snapshot(&self) -> LoopSnapshot {
        LoopSnapshot {
            run_id: self.run_id().clone(),
            status: self.status(),
            turn_count: 0,
        }
    }
    /// 请求中断正在运行的 Loop，调用方仍须等待 run 返回。
    fn abort(&self) -> AbortResult;
}
/// 为即将启动的 Run 分配独立句柄，创建失败时还没有进入执行阶段。
pub trait LoopFactory: Send + Sync {
    type Handle: LoopHandle;
    /// 绑定输入与取消信号，执行由返回句柄的 run 方法单独启动。
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError>;
}

/// 句柄创建失败，当前输入可以按启动失败结算。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{reason}")]
pub struct LoopCreateError {
    pub reason: String,
}
/// 记录阻止后续业务阶段或下一 Turn 的首个原因。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum StopReason {
    MaxTurns,
    MaxTokens,
    MaxToolCalls,
    MaxDuration,
    MaxContinuations,
    UnknownUsage,
    Requested(String),
}
/// 标识业务处理、扩展回调或清理中发生错误的具体位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ErrorPhase {
    LoopStart,
    TurnStart,
    ContextAssembly,
    ModelRequest,
    ToolExecution,
    Finalize,
    TurnEnd,
    Continuation,
    Cleanup,
    LoopEnd,
}

/// 供上层按原因处理错误，避免依赖可读消息文本。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopErrorReason {
    HandlerFailed,
    ContextLimitExceeded,
    Transient,
    InvalidRequest,
    Cancelled,
    BeforeHook,
    AfterHook,
    Event,
    FinalizeIncomplete,
    ContinuationFailed,
    CleanupFailed,
    HandleAlreadyStarted,
}
/// 错误归属与恢复提示。跨 Turn 的清理错误可以没有 turn_id。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopError {
    /// 在具体轮次中发生时填写，Loop 级事件和清理可以为空。
    pub turn_id: Option<crate::TurnId>,
    pub phase: ErrorPhase,
    pub reason: LoopErrorReason,
    pub message: String,
    /// 扩展可据此判断能否恢复，是否续推仍须经过引擎预算检查。
    pub retryable: bool,
}
impl std::fmt::Display for LoopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}/{:?}: {}", self.phase, self.reason, self.message)
    }
}
/// 普通业务阶段按上下文装配、模型请求、工具执行的顺序推进。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    ContextAssembly,
    ModelRequest,
    ToolExecution,
}

/// 扩展可订阅的执行边界，事件接收方只能观察当前上下文。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopEvent {
    LoopStart,
    TurnStart,
    Before(Phase),
    After(Phase),
    TurnEnd,
    LoopEnd,
}

/// 记录阶段处理器的实际执行情况，供后置钩子和报告使用。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PhaseResult {
    NotExecuted,
    Completed,
    Failed,
}

/// 给引擎的续推建议，记录提出请求的来源和原因。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Continuation {
    pub is_continue: bool,
    pub source: String,
    pub reason: String,
}

/// 单次 Run 的共享预算。未设置的项不施加对应上限。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopLimits {
    pub max_turns: Option<u32>,
    /// 累计模型输入和输出 token 达到该值时禁止后续请求。
    pub max_tokens: Option<u64>,
    /// 按原始工具批次中的调用数累计。
    pub max_tool_calls: Option<u32>,
    /// 从 Run 开始计时，达到时限后发出协作取消并等待清理。
    pub max_duration: Option<std::time::Duration>,
    /// 只统计首轮之后实际启动的轮数。
    pub max_continuations: Option<u32>,
}

/// 每轮独立保存消息、模型回复及工具结果，结算后供本 Run 后续轮读取。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnData {
    pub messages: Vec<crate::KernelMessage>,
    /// 本轮模型输出文本，供后续阶段或下一 Turn 装配上下文。
    pub model_response: String,
    pub tool_calls: Vec<String>,
    /// 每项与本轮同一位置的 tool_calls 相对应。
    pub tool_results: Vec<ToolResult>,
}

impl From<Phase> for ErrorPhase {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::ContextAssembly => Self::ContextAssembly,
            Phase::ModelRequest => Self::ModelRequest,
            Phase::ToolExecution => Self::ToolExecution,
        }
    }
}
impl From<LoopEvent> for ErrorPhase {
    fn from(event: LoopEvent) -> Self {
        match event {
            LoopEvent::LoopStart => Self::LoopStart,
            LoopEvent::TurnStart => Self::TurnStart,
            LoopEvent::Before(p) | LoopEvent::After(p) => p.into(),
            LoopEvent::TurnEnd => Self::TurnEnd,
            LoopEvent::LoopEnd => Self::LoopEnd,
        }
    }
}
/// 阶段执行审计，跳过时额外保留具体原因。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PhaseRecord {
    pub phase: Phase,
    pub result: PhaseResult,
    pub skipped: Option<SkipReason>,
}
/// 区分用户取消、运行限制和前置阶段错误。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SkipReason {
    Cancelled,
    Stopped(StopReason),
    PriorError(LoopErrorReason),
}
