//! 进程内对话调度契约。提交回执描述受理状态，最终结果通过同一实例的句柄领取。

use super::{
    AgentId, AgentInstanceId, LoopOutcome, LoopStatus, RunId, RuntimeId, SubmissionId, UsageSummary,
};
use crate::{CancellationToken, SessionId};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// 随单次输入交付的附件，携带原始字节及可选媒体类型。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    /// 展示给模型或上下文装配器的附件名称。
    pub name: String,
    /// 调用方提供的媒体类型，可用于选择解析方式。
    pub media_type: Option<String>,
    /// 附件原始字节，与正文一起随提交传递。
    pub content: Vec<u8>,
}
/// 用户的一次输入。附件和正文在排队时一起保留。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    /// 保持调用方传入的顺序；缺省为空列表。
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}
impl Prompt {
    /// 构造仅含正文的输入，附件列表为空。
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// 实例的工具名单。显式空白名单表示禁用全部工具，黑名单优先。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolPolicy {
    /// 省略时不施加白名单限制；空列表和省略具有不同含义。
    pub allow: Option<Vec<String>>,
    /// 显式禁止的工具名，覆盖白名单中的同名项。
    #[serde(default)]
    pub deny: Vec<String>,
}
/// 一次实例代次使用的模型配置，区分提供方、模型名和请求参数。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
    /// 提供给模型请求的参数；Loop 另行维护整个 Run 的累计预算。
    pub max_tokens: Option<u64>,
}
impl ModelRef {
    /// 选定提供方与模型，其余请求参数由适配器采用默认值。
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            ..Self::default()
        }
    }
}
/// 按键稳定排序的扩展配置，参与同一实例的配置一致性比较。
pub type AgentExtras = BTreeMap<String, serde_json::Value>;

/// 同一会话复用实例时，规范化后的选项必须与首次受理时一致。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentOptions {
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_type: String,
    pub system_prompt: String,
    /// 实例复用检查也会比较这些扩展值。
    #[serde(default)]
    pub extras: AgentExtras,
    /// 缺省时使用 RuntimeConfig 的默认工具名单。
    pub tool_policy: Option<ToolPolicy>,
    /// 缺省时使用运行时的默认模型快照。
    pub model: Option<ModelRef>,
}
impl AgentOptions {
    /// 创建 assistant 类型的配置，工具策略和模型可由运行时补全。
    pub fn new(agent_id: AgentId, name: impl Into<String>) -> Self {
        Self {
            agent_id,
            agent_name: name.into(),
            agent_type: "assistant".into(),
            ..Self::default()
        }
    }
}
/// 通过运行时、会话和实例三个标识定位一个具体代次。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentIdentity {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
}
/// 实例发布时冻结的配置快照，同代次的多个 Run 共享它。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentContext {
    pub identity: AgentIdentity,
    /// 运行时分配的实例序号，同一会话重新建实例时会获得新代次。
    pub generation: u64,
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_type: String,
    pub system_prompt: String,
    pub extras: AgentExtras,
    pub tool_policy: ToolPolicy,
    pub model: ModelRef,
}
/// 向指定会话提交一条输入，同时声明希望复用的实例配置。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunAgentRequest {
    pub session_id: SessionId,
    pub prompt: Prompt,
    pub agent_options: AgentOptions,
}
impl RunAgentRequest {
    /// 将路由、输入与配置组合成一次独立提交。
    pub fn new(session_id: SessionId, prompt: Prompt, agent_options: AgentOptions) -> Self {
        Self {
            session_id,
            prompt,
            agent_options,
        }
    }
}

/// 绑定一次 Run 的进程内输入。克隆后共享实例快照和该 Run 的取消信号。
#[derive(Clone, Debug)]
pub struct LoopInput {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub prompt: Prompt,
    /// 同代次各 Run 共享该不可变快照。
    pub agent_context: Arc<AgentContext>,
    /// 每个新 Run 使用独立令牌，前一次中断不会传给队列中的下一项。
    pub cancellation: CancellationToken,
}
impl LoopInput {
    /// 获取同一取消信号的句柄，供等待中的服务协作退出。
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }
}

/// 受理瞬间的调度状态。排队输入在出队时才分配 RunId。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunDisposition {
    Started { run_id: RunId },
    Queued { position: usize },
}
/// 调用方使用 submission_id 在对应实例上等待终态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAgentReceipt {
    /// 即使暂在队列中，也可用此标识等待输入终态。
    pub submission_id: SubmissionId,
    /// 提交所属的实例代次，便于与会话重建区分。
    pub instance_id: AgentInstanceId,
    pub disposition: RunDisposition,
}
/// Runtime 从身份匹配的 Loop 报告提取的运行结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    /// 成功结算的助手正文，旧报告反序列化时允许缺省。
    #[serde(default)]
    pub reply: Option<String>,
    /// 预算耗尽或扩展请求停止等原因从 Loop 原样传递。
    pub stop_reason: Option<super::StopReason>,
    /// 该 Run 实际结算的 Turn 数。
    pub turn_count: usize,
    pub usage: UsageSummary,
    /// 清理已完成、允许释放且无清理错误时为真。
    pub safe_exit: bool,
    pub errors: Vec<super::LoopError>,
}
/// 每个已受理输入都有终态，包括从未进入 Loop 的输入。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmissionOutcome {
    Executed(RunReport),
    CancelledBeforeStart,
    NotProcessed(NotProcessedReason),
}
/// 说明输入为何没有执行；前一 Run 失败时携带其标识和原始错误。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotProcessedReason {
    Failed {
        run_id: RunId,
        errors: Vec<super::LoopError>,
    },
    StartFailed,
    Faulted,
    Closing,
}
/// 按提交标识交付的终态，记录执行结果和用户取消请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionReport {
    pub submission_id: SubmissionId,
    /// 输入在队列中直接结算时为空；已占用活动槽的输入具有标识。
    pub run_id: Option<RunId>,
    pub outcome: SubmissionOutcome,
    /// 显式 abort 请求的受理事实，与最终执行结果分开记录。
    pub abort_requested: bool,
    pub errors: Vec<AgentError>,
}

/// 取消请求的受理结果。运行是否结束仍由最终报告确认。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbortDisposition {
    Accepted,
    AlreadyInterrupting,
    NotRunning,
    StaleRun,
}
/// 返回本次取消所观察到的实例和活动 Run，便于判断目标是否已轮换。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbortReceipt {
    pub instance_id: AgentInstanceId,
    pub run_id: Option<RunId>,
    pub disposition: AbortDisposition,
}

/// 实例对外的派生状态；关闭和故障状态优先于运行状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    Idle,
    Running,
    Interrupting,
    Faulted,
    Disposing,
    Disposed,
}
/// 实例的一次只读观测，订阅者可用版本号识别合并的更新。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub identity: AgentIdentity,
    pub status: AgentStatus,
    /// 活动槽已预留后即有 RunId，此时 Loop 可能尚未创建。
    pub active_run: Option<RunId>,
    /// 已经绑定句柄时可观察到的执行器状态。
    pub loop_status: Option<LoopStatus>,
    pub abort_requested: bool,
    /// 等待活动槽释放的输入数量，不含当前 Run。
    pub queued_inputs: usize,
    /// 本代次每次发布快照递增，供订阅者发现跳过的更新。
    pub version: u64,
}

/// 控制整个 Runtime 的受理门禁，开始关闭后拒绝新输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeLifecycle {
    Open,
    Closing,
    Closed,
}
/// Graceful 排空已受理输入；AbortActive 取消活动 Run 并结算排队输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShutdownMode {
    Graceful,
    AbortActive,
}

/// 实例上限、排队容量、等待时限及终态保留策略。
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// 同一 Runtime 可同时占用的会话条目，上限包含正在创建的实例。
    pub max_instances: usize,
    /// 每个实例可排队的输入数，另有一个正在运行的位置。
    pub max_pending_inputs: usize,
    /// 会话准备操作可等待的最长时间。
    pub creation_timeout: Duration,
    /// 关闭时等待 worker 退出的时限，超时后可继续等待原 worker。
    pub drain_timeout: Duration,
    /// 已完成报告可供后续查询的最长时间。
    pub outcome_retention: Duration,
    /// 每个实例最多缓存的已完成报告数。
    pub outcome_capacity: usize,
    pub default_model: ModelRef,
    pub default_tool_policy: ToolPolicy,
}
impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_instances: 128,
            max_pending_inputs: 64,
            creation_timeout: Duration::from_secs(30),
            drain_timeout: Duration::from_secs(30),
            outcome_retention: Duration::from_secs(3600),
            outcome_capacity: 1024,
            default_model: ModelRef::new("default", "default"),
            default_tool_policy: ToolPolicy::default(),
        }
    }
}

/// 调度、会话、代次及等待错误，调用方可按稳定错误码分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum AgentError {
    #[error("invalid agent request")]
    InvalidInput,
    #[error("invalid runtime configuration")]
    ConfigError,
    #[error("agent instance not found")]
    NotFound,
    #[error("agent instance is closing")]
    Closing,
    #[error("agent instance was closed during creation")]
    ClosingDuringCreation,
    #[error("agent instance was disposed")]
    Disposed,
    #[error("runtime is closing or closed")]
    RuntimeClosed,
    #[error("instance limit reached")]
    InstanceLimit,
    #[error("pending input queue full")]
    QueueFull,
    #[error("session preparation timed out")]
    CreationTimeout,
    #[error("session preparation was interrupted")]
    CreationInterrupted,
    #[error("worker task failed")]
    WorkerFaulted,
    #[error("agent instance faulted")]
    InstanceFaulted,
    #[error("loop creation failed")]
    LoopCreateFailed,
    #[error("session service unavailable")]
    SessionUnavailable,
    #[error("session load failed")]
    SessionLoadFailed,
    #[error("session creation failed")]
    SessionCreateFailed,
    #[error("session does not exist")]
    SessionNotFound,
    #[error("agent options conflict")]
    AgentOptionsConflict,
    #[error("stale instance generation")]
    StaleInstance,
    #[error("loop report identity mismatch")]
    StaleReport,
    #[error("worker cleanup timed out")]
    CleanupTimeout,
    #[error("outcome expired")]
    ReportExpired,
    #[error("unknown identity")]
    UnknownId,
    #[error("run cancelled before start")]
    CancelledBeforeStart,
}
impl AgentError {
    /// 提供给传输适配器和诊断系统的稳定标识。
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "agent.runtime.invalid_input",
            Self::ConfigError => "agent.runtime.config_error",
            Self::NotFound => "agent.runtime.instance_not_found",
            Self::Closing | Self::ClosingDuringCreation => "agent.runtime.instance_closing",
            Self::Disposed => "agent.runtime.disposed",
            Self::RuntimeClosed => "agent.runtime.shutting_down",
            Self::InstanceLimit => "agent.runtime.instance_limit",
            Self::QueueFull => "agent.runtime.queue_full",
            Self::CreationTimeout => "agent.runtime.creation_timeout",
            Self::CreationInterrupted => "agent.runtime.creation_interrupted",
            Self::WorkerFaulted => "agent.runtime.worker_faulted",
            Self::InstanceFaulted => "agent.runtime.instance_faulted",
            Self::LoopCreateFailed => "agent.runtime.loop_create_failed",
            Self::SessionUnavailable => "agent.runtime.session_unavailable",
            Self::SessionLoadFailed => "agent.runtime.session_load_failed",
            Self::SessionCreateFailed => "agent.runtime.session_create_failed",
            Self::SessionNotFound => "agent.runtime.session_not_found",
            Self::AgentOptionsConflict => "agent.runtime.options_conflict",
            Self::StaleInstance => "agent.runtime.stale_instance",
            Self::StaleReport => "agent.runtime.stale_report",
            Self::CleanupTimeout => "agent.runtime.cleanup_timeout",
            Self::ReportExpired => "agent.runtime.report_expired",
            Self::UnknownId => "agent.runtime.unknown_id",
            Self::CancelledBeforeStart => "agent.runtime.cancelled_before_start",
        }
    }
}
impl AgentContext {
    /// 复制实例定位信息，供报告或外部组件进行代次校验。
    pub fn identity(&self) -> AgentIdentity {
        self.identity.clone()
    }
}
