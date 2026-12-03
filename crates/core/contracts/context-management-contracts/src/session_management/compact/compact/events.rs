//! compact 的事件契约。

use crate::SessionId;
use crate::session_management::DecisionAction;
use crate::session_management::compact::CompactTrigger;
use crate::session_management::compact::CompactionResult;
use crate::session_management::compact::compact_prepare::{PrefixFingerprint, PreparedLease};
use crate::session_management::context::RequestContext;
use crate::session_management::pending_deps::ModelId;
use crate::session_management::pending_deps::QuerySource;
use crate::session_management::session::{Message, MessageId, MessageRevision};
use crate::session_management::transcript::OperationId;

/// `compact.pre_compact` 的载荷。引擎调用前经 `waterfall` 允许扩展取消或覆盖压缩参数。
#[derive(Clone, Debug)]
pub struct PreCompactPayload {
    pub session_id: SessionId,
    pub messages: Vec<Message>,
    pub model: ModelId,
    pub trigger: CompactTrigger,
    pub custom_instructions: Option<String>,
    pub query_source: QuerySource,
}

/// 压缩 hook 可选择的引擎执行范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactHookStrategy {
    Full,
    Partial,
}

/// 这些消息保留在压缩后的视图中。消息 ID 在本次压缩的输入修订中解析。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactKeepConfig {
    pub message_ids: Vec<MessageId>,
}

/// `compact.pre_compact` 的决策。
#[derive(Clone, Debug)]
pub struct PreCompactDecision {
    pub action: DecisionAction,
    pub custom_instructions_override: Option<String>,
    pub strategy_override: Option<CompactHookStrategy>,
    pub additional_keep_config: Option<CompactKeepConfig>,
}

/// `compact.post_compact` 的载荷。引擎返回候选后、校验及提交前，经 `waterfall` 分发。
#[derive(Clone, Debug)]
pub struct PostCompactPayload {
    pub session_id: SessionId,
    pub messages: Vec<Message>,
    pub model: ModelId,
    pub trigger: CompactTrigger,
    pub query_source: QuerySource,
    pub candidate: CompactionResult,
}

/// `compact.post_compact` 的决策。此阶段仅接受 `Final`。
#[derive(Clone, Debug)]
pub struct PostCompactDecision {
    pub action: DecisionAction,
    pub custom_instructions_override: Option<String>,
    pub strategy_override: Option<CompactHookStrategy>,
    pub additional_keep_config: Option<CompactKeepConfig>,
}

/// 压缩终态通知里的清理原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupReason {
    CompactCompleted,
    ManualCompactCompleted,
    SessionReset,
    ErrorRecovery,
}

/// `compact.completed` 的载荷，压缩收尾后通过 `emit` 通知。
#[derive(Clone)]
pub struct CompactCompletedArgs {
    pub session_id: SessionId,
    pub operation_id: OperationId,
    pub reason: CleanupReason,
    pub trigger: CompactTrigger,
    pub query_source: QuerySource,
    pub revision: MessageRevision,
}

/// `compact.triggered` 的输入，通过 `waterfall` 查询并接入可复用的预备摘要。
#[derive(Clone)]
pub struct CompactTriggeredArgs {
    pub session_id: SessionId,
    pub messages: Vec<Message>,
    pub model: ModelId,
    pub current_tokens: u64,
    pub compact_threshold_tokens: u64,
    pub policy_fingerprint: PrefixFingerprint,
    pub request: RequestContext,
    pub trigger: CompactTrigger,
    pub interceptable: bool,
}

/// `compact.manual_requested` 的输入，通过 `waterfall` 允许响应式策略接管手动压缩。
#[derive(Clone)]
pub struct CompactManualRequestedArgs {
    pub session_id: SessionId,
    pub trigger: CompactTrigger,
    pub custom_instructions: Option<String>,
    pub interceptable: bool,
}

/// `compact.triggered` 的决策，决定是否使用预备摘要。
pub enum CompactTriggeredDecision {
    Continue,
    UsePreparedSummary(PreparedLease),
}

/// `compact.manual_requested` 的决策，决定是否使用响应式压缩结果。
pub enum CompactManualRequestedDecision {
    Continue,
    UseCompactionResult(Box<CompactionResult>),
}

/// 自动或响应式压缩开始时通过 `emit` 发布 `session.next.compaction.started`。
#[derive(Clone, Debug)]
pub struct CompactionStarted {
    pub session_id: SessionId,
    pub operation_id: OperationId,
    pub trigger: CompactTrigger,
}

/// `session.next.compaction.delta` 通过 `waterfall` 分发摘要增量，输入与输出均为此类型。
#[derive(Clone, Debug)]
pub struct CompactionDelta {
    pub session_id: SessionId,
    pub operation_id: OperationId,
    pub text: String,
}

/// `session.next.compaction.ended` 通过 `waterfall` 分发压缩终态，输入与输出均为此类型。
/// `operation_id` 与同一次压缩的 `CompactionStarted`、`CompactionDelta` 一致，供订阅方关联合并展示；未生成摘要消息的终态（如创建消息前取消）`message_id` 为 `None`。
#[derive(Clone, Debug)]
pub struct CompactionEnded {
    pub session_id: SessionId,
    pub operation_id: OperationId,
    pub message_id: Option<MessageId>,
    pub reason: CompactionEndReason,
    pub error: Option<String>,
    pub pre_tokens: Option<u64>,
    pub post_tokens: Option<u64>,
    pub summary_text: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionEndReason {
    Auto,
    Aborted,
}

/// `session.compacted` 的 SSE 载荷，提交完成后使用 `emit`。
#[derive(Clone, Debug)]
pub struct SessionCompacted {
    pub session_id: SessionId,
    pub operation_id: OperationId,
    pub revision: MessageRevision,
}

/// `compact_boundary` 的 SSE 载荷，边界写入后使用 `emit`。
#[derive(Clone, Debug)]
pub struct CompactBoundary {
    pub session_id: SessionId,
    pub operation_id: OperationId,
}

pub type OnPreCompact = fn(PreCompactPayload) -> PreCompactDecision;
pub type OnPostCompact = fn(PostCompactPayload) -> PostCompactDecision;
pub type OnCompactCompleted = fn(CompactCompletedArgs);
pub type OnCompactTriggered = fn(CompactTriggeredArgs) -> CompactTriggeredDecision;
pub type OnCompactManualRequested =
    fn(CompactManualRequestedArgs) -> CompactManualRequestedDecision;
pub type OnCompactionStarted = fn(CompactionStarted);
pub type OnCompactionDelta = fn(CompactionDelta) -> CompactionDelta;
pub type OnCompactionEnded = fn(CompactionEnded) -> CompactionEnded;
pub type OnSessionCompacted = fn(SessionCompacted);
pub type OnCompactBoundary = fn(CompactBoundary);
