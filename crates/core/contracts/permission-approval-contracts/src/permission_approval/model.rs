use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Trusted identity and request scope.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct AskScope {
    /// Authenticated subject.
    pub subject: String,
    /// Workspace boundary.
    pub workspace: Option<String>,
    /// Session boundary.
    pub session: Option<String>,
}

/// Access established by the trusted host, not by the request body.
/// TODO(权限审批衔接)：权限事件进入审批时的可信访问上下文映射待对接；不从未验证的请求字段建立回复权限。
#[derive(Clone, Debug)]
pub struct ApprovalAccess {
    /// Authorized scope.
    pub scope: AskScope,
    /// Whether this caller can submit user decisions.
    pub can_reply: bool,
}

/// Immutable association with the applicant's operation.
/// TODO(权限审批衔接)：真实工具事件如何提供 operation_id、关联键及参数摘要，由调用方契约确认。
/// Ask 只保存与比较这些关联资料，不负责生成工具参数摘要或执行原操作。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AskCorrelation {
    /// Business category.
    pub category: String,
    /// Applicant operation identifier.
    pub operation_id: String,
    /// Digest of immutable execution inputs.
    pub binding_digest: [u8; 32],
}

/// User-visible materials without executable callbacks.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AskPresentation {
    /// Short title.
    pub title: String,
    /// Explanation.
    pub message: String,
    /// Structured display data.
    pub details: Value,
}

/// Semantically comparable creation input; timeout is compared before resolving defaults.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateAskRequest {
    /// Request owner.
    pub scope: AskScope,
    /// Creation retry key within scope.
    pub idempotency_key: String,
    /// Frozen business binding.
    pub correlation: AskCorrelation,
    /// Confirmation materials.
    pub presentation: AskPresentation,
    /// Positive timeout or configured default.
    pub timeout: Option<Duration>,
    /// Optional server-generated long-term authorization plan.
    /// TODO(权限审批衔接)：真实调用方如何生成并提供授权计划尚未接入，不从原始事件自动推导。
    pub always_plan: Option<super::AlwaysAuthorizationPlan>,
}

/// Request decision lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AskState {
    /// Awaiting a user decision.
    Pending,
    /// Approved for this request.
    Approved,
    /// Rejected by the user.
    Rejected,
    /// Cancelled by the applicant or closing scope.
    Cancelled,
    /// No decision before its deadline.
    Expired,
}

/// Accepted reply choices.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ReplyChoice {
    /// Approve the bound operation once.
    Once,
    /// Approve once and request its offered long-term effect.
    Always,
    /// Reject the operation.
    Reject,
}

/// A user decision; never supplies new authorization parameters.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplyAsk {
    /// Target random request ID.
    pub request_id: String,
    /// Stable retry key.
    pub command_id: String,
    /// User choice.
    pub choice: ReplyChoice,
    /// Optional feedback.
    pub message: Option<String>,
}

/// Explicit cancellation shares the reply command-key namespace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CancelAsk {
    /// Target request.
    pub request_id: String,
    /// Stable retry key.
    pub command_id: String,
}

/// Complete observable business record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AskRequestView {
    /// Random business identifier.
    pub id: String,
    /// Owner scope.
    pub scope: AskScope,
    /// Frozen operation binding.
    pub correlation: AskCorrelation,
    /// Display materials.
    pub presentation: AskPresentation,
    /// Current decision state.
    pub state: AskState,
    /// Whole-record business revision.
    pub revision: u64,
    /// Creation wall-clock milliseconds.
    pub created_at: u64,
    /// Display deadline in wall-clock milliseconds.
    pub deadline_at: u64,
    /// Decision wall-clock timestamp.
    pub terminal_at: Option<u64>,
    /// Final completion wall-clock timestamp.
    pub completed_at: Option<u64>,
    /// Offered choices fixed when creating the request.
    pub allowed_replies: Vec<ReplyChoice>,
    /// Original accepted user choice.
    pub requested_reply: Option<ReplyChoice>,
    /// Actual long-term result; unknown has no effective choice.
    pub effective_reply: Option<ReplyChoice>,
    /// Whether Always was explicitly downgraded.
    pub was_downgraded: bool,
    /// Separate long-term effect status.
    pub effect_state: super::AlwaysEffectState,
    /// 被级联取消时，引起取消的那个请求的 ID。
    pub cancelled_by: Option<String>,
    /// 附带的提示，例如连续超时后提示可能无人值守。
    pub notes: Vec<String>,
}

/// Create response includes existing records on equivalent retries.
#[derive(Clone, Debug)]
pub struct CreateAskReceipt {
    /// Latest observable state.
    pub request: AskRequestView,
    /// True only for the initial insertion.
    pub created: bool,
}

/// Immutable decision identity with a fresh record on replay.
#[derive(Clone, Debug)]
pub struct ReplyReceipt {
    /// Accepted command identity.
    pub decision_id: String,
    /// Version where the command was accepted.
    pub accepted_revision: u64,
    /// Latest record including effect completion.
    pub request: AskRequestView,
    /// True only for a new transition.
    pub applied: bool,
    /// Whether the command was replayed.
    pub replayed: bool,
}

/// Cancellation returns the same replay semantics.
pub type CancelReceipt = ReplyReceipt;
/// A completed business decision and its actual effect result.
pub type AskResolution = AskRequestView;

/// Pending list pagination is stable by random request ID.
#[derive(Clone, Debug)]
pub struct PendingAskQuery {
    /// Exact authorized scope.
    pub scope: AskScope,
    /// Exclusive cursor.
    pub after: Option<String>,
    /// Requested maximum page size.
    pub limit: usize,
}

/// Bounded pending page.
#[derive(Clone, Debug)]
pub struct PendingAskPage {
    /// Pending records in cursor order.
    pub requests: Vec<AskRequestView>,
    /// Last returned ID when another page exists.
    pub next: Option<String>,
}

/// Counts from an explicit scope cancellation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CancelScopeReceipt {
    /// Pending records cancelled.
    pub cancelled: usize,
    /// Pending records already due.
    pub expired: usize,
    /// Already decided records.
    pub skipped: usize,
}

/// Approval failures never mean approval.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ApprovalError {
    /// Invalid data, timeout, or identifier.
    #[error("invalid approval request: {0}")]
    InvalidRequest(String),
    /// The choice was not offered.
    #[error("approval choice was not offered")]
    InvalidChoice,
    /// Missing or unauthorized request.
    #[error("approval request not found")]
    NotFound,
    /// Retry key reused with different semantic input.
    #[error("approval idempotency conflict")]
    IdempotencyConflict,
    /// A different command already finalized the request.
    #[error("approval is already finalized: {0:?}")]
    AlreadyFinalized(AskState),
    /// A configured resource boundary was exceeded.
    #[error("approval capacity exceeded")]
    CapacityExceeded,
    /// Secure random ID generation failed.
    #[error("approval randomness unavailable")]
    RandomnessUnavailable,
    /// Required business capability is unavailable.
    #[error("approval service unavailable")]
    Unavailable,
    /// Backend failure.
    #[error("approval store failure: {0}")]
    StoreFailure(String),
}
