//! compact 的事件契约。

use crate::QuerySource;
use crate::SessionId;
use crate::session_management::DecisionAction;
use crate::session_management::compact::CompactError;
use crate::session_management::compact::CompactTrigger;
use crate::session_management::compact::CompactionResult;
use crate::session_management::compact::compact_prepare::{PrefixFingerprint, PreparedLease};
use crate::session_management::context::RequestContext;
use crate::session_management::session::{Message, MessageId, MessageRevision};
use crate::session_management::transcript::OperationId;
use core_contracts::ModelRef;
use serde::{Deserialize, Serialize};

/// `pre/compact` 的载荷。引擎调用前经 `waterfall` 允许扩展取消或覆盖压缩参数。
#[derive(Clone, Debug)]
pub struct PreCompactPayload {
    pub session_id: SessionId,
    pub messages: Vec<Message>,
    pub model: ModelRef,
    pub trigger: CompactTrigger,
    pub custom_instructions: Option<String>,
    pub query_source: QuerySource,
}

/// `pre/compact` 的决策。
#[derive(Clone, Debug)]
pub struct PreCompactDecision {
    pub action: DecisionAction,
    pub custom_instructions_override: Option<String>,
    /// 直接作为压缩结果使用的内容：给出后不再调用压缩引擎。
    pub provided_result: Option<CompactionResult>,
}

/// `post/compact` 的载荷。引擎返回候选后、校验及提交前，经 `waterfall` 分发。
///
/// `summary` 是模型返回的纯摘要正文；`summary_text` 是写入转录的摘要消息正文（固定前缀 +
/// 去除 `<analysis>`/`<summary>` 草稿后的内容），两者都随候选结果给出，订阅方不必再解构消息。
///
/// 压缩在引擎阶段失败或被取消时同样分发一次：此时 `failure` 给出失败原因，`candidate` 是没有
/// 摘要的空壳（`messages_summarized` 为 0），`summary` 与 `summary_text` 为空串。订阅方以
/// `failure` 是否有值区分两种载荷。
#[derive(Clone, Debug)]
pub struct PostCompactPayload {
    pub session_id: SessionId,
    pub messages: Vec<Message>,
    pub model: ModelRef,
    pub trigger: CompactTrigger,
    pub query_source: QuerySource,
    pub candidate: CompactionResult,
    /// 模型返回的纯摘要正文，未拼接消息前缀。
    pub summary: String,
    /// 写入转录的摘要消息正文。
    pub summary_text: String,
    /// 引擎阶段失败或被取消的原因；候选结果已生成时为空。
    pub failure: Option<CompactError>,
}

/// `post/compact` 的决策。此阶段仅接受 `Final`。
#[derive(Clone, Debug)]
pub struct PostCompactDecision {
    pub action: DecisionAction,
    /// 替换候选结果：给出后用这份结果落库。
    pub result_override: Option<CompactionResult>,
    /// 压缩提交后是否允许自动继续。旧生态的 `experimental.compaction.autocontinue`
    /// 输出 `/enabled`，这里是其内核落点。
    pub autocontinue_enabled: bool,
}

/// 压缩终态通知里的清理原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupReason {
    CompactCompleted,
    ManualCompactCompleted,
    SessionReset,
    ErrorRecovery,
}

/// `session-management/compact/completed` 的业务属性，压缩收尾后通过 `emit` 通知；会话归属在外层。
#[derive(Clone)]
pub struct CompactCompletedArgs {
    pub operation_id: OperationId,
    pub reason: CleanupReason,
    pub trigger: CompactTrigger,
    pub query_source: QuerySource,
    pub revision: MessageRevision,
}

/// `compact/triggered` 的输入，通过 `waterfall` 查询并接入可复用的预备摘要。
#[derive(Clone)]
pub struct CompactTriggeredArgs {
    pub session_id: SessionId,
    pub messages: Vec<Message>,
    pub model: ModelRef,
    pub current_tokens: u64,
    pub compact_threshold_tokens: u64,
    pub policy_fingerprint: PrefixFingerprint,
    pub request: RequestContext,
    pub trigger: CompactTrigger,
    pub interceptable: bool,
}

/// `compact/manual-requested` 的输入，通过 `waterfall` 允许响应式策略接管手动压缩。
#[derive(Clone)]
pub struct CompactManualRequestedArgs {
    /// 触发手动压缩的会话。
    pub session_id: SessionId,
    /// 请求来源。
    pub trigger: CompactTrigger,
    /// 调用方提供的摘要要求。
    pub custom_instructions: Option<String>,
    /// 是否允许接管。
    pub interceptable: bool,
    /// 与原请求及恢复日志一致的操作编号。
    pub operation_id: String,
    /// 本次压缩的截止时间，接管时不重新计时。
    pub deadline: std::time::Instant,
    /// 同一执行尝试的取消信号，接管后仍能响应中断。
    pub cancellation: core_contracts::CancellationToken,
}

/// `compact/triggered` 的决策，决定是否使用预备摘要。
pub enum CompactTriggeredDecision {
    Continue,
    UsePreparedSummary(PreparedLease),
}

/// `compact/manual-requested` 的决策，决定是否使用响应式压缩结果。
pub enum CompactManualRequestedDecision {
    /// 未接管：主流程按默认路径（`pre/compact` + 压缩引擎）处理。
    Continue,
    /// 已接管并生成摘要：主流程以这份结果提交，不再调用压缩引擎。
    UseCompactionResult(Box<CompactionResult>),
    /// 已接管但未成功（失败或中止）：这次手动压缩直接结束，不回退默认路径。
    ///
    /// 为何需要：此前没有这个取值，接管失败只能借瀑布事件的错误通道表达，主流程要靠错误
    /// 来源链下转型才能还原压缩错误；失败是压缩的正常终态之一，应当作为决策返回。
    TakeoverFailed {
        /// 错误码：`aborted` 表示中止，其余为失败码。进入日志与 `compaction/ended` 的错误位。
        error_code: String,
        /// 失败原因：错误种类名，供主流程还原压缩错误；不带错误正文，避免进入日志与事件。
        reason: String,
    },
}

/// `session-management/compaction/started` 的业务属性，自动或响应式压缩开始时通过 `emit` 发布；会话归属在外层。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactionStarted {
    pub operation_id: OperationId,
    pub trigger: CompactTrigger,
}

/// `session-management/compaction/delta` 的业务属性，通过 `emit` 分发摘要增量；会话归属在外层。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactionDelta {
    pub operation_id: OperationId,
    pub text: String,
}

/// `session-management/compaction/ended` 的业务属性，通过 `emit` 分发压缩终态；会话归属在外层。
/// `operation_id` 与同一次压缩的 `CompactionStarted`、`CompactionDelta` 一致，供订阅方关联合并展示；未生成摘要消息的终态（如创建消息前取消）`message_id` 为 `None`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactionEnded {
    pub operation_id: OperationId,
    pub message_id: Option<MessageId>,
    pub reason: CompactionEndReason,
    /// 触发来源：wire 的 `session.next.compaction.ended.reason` 只有 `auto` / `manual`，
    /// 由它决定（`auto` 与 `reactive` 都归 `auto`）。
    pub trigger: CompactTrigger,
    /// 第 12 节近期交互轨迹正文：wire 的 `recent` 字段，没有轨迹时为空串。
    pub recent: Option<String>,
    pub error: Option<String>,
    pub pre_tokens: Option<u64>,
    pub post_tokens: Option<u64>,
    pub summary_text: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionEndReason {
    Auto,
    Aborted,
}

/// `session-management/session/compacted` 的业务属性，提交完成后使用 `emit`；会话归属在外层。
/// 字段与 SSE `session.compacted` 的载荷一一对应，投影时补上 `sessionID`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionCompacted {
    pub operation_id: OperationId,
    pub revision: MessageRevision,
    /// 触发来源：wire 的 `session.compacted.trigger`。
    pub trigger: CompactTrigger,
}

/// `session-management/compact/boundary` 的业务属性，边界写入后使用 `emit`；会话归属在外层。
/// 字段与 SSE `compact_boundary` 的载荷一一对应，投影时补上 `sessionID`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactBoundary {
    pub operation_id: OperationId,
    /// 触发来源（`auto` / `manual`）。
    pub trigger: CompactTrigger,
    /// 压缩前的上下文 token 数。
    pub pre_tokens: u64,
    /// 本次被压缩的消息条数。
    pub messages_summarized: u32,
    /// 压缩边界之后是否仍保留了未压缩的消息段。
    pub preserved_segment: bool,
}

pub type OnPreCompact = fn(PreCompactPayload) -> PreCompactDecision;
pub type OnPostCompact = fn(PostCompactPayload) -> PostCompactDecision;
pub type OnCompactCompleted = fn(core_domain_events::EventEnvelope<CompactCompletedArgs>);
pub type OnCompactTriggered = fn(CompactTriggeredArgs) -> CompactTriggeredDecision;
pub type OnCompactManualRequested =
    fn(CompactManualRequestedArgs) -> CompactManualRequestedDecision;
pub type OnCompactionStarted = fn(core_domain_events::EventEnvelope<CompactionStarted>);
pub type OnCompactionDelta = fn(core_domain_events::EventEnvelope<CompactionDelta>);
pub type OnCompactionEnded = fn(core_domain_events::EventEnvelope<CompactionEnded>);
pub type OnSessionCompacted = fn(core_domain_events::EventEnvelope<SessionCompacted>);
pub type OnCompactBoundary = fn(core_domain_events::EventEnvelope<CompactBoundary>);
