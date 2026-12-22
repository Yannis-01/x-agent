use core_contracts::AgentIdentity;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

/// 一次审批请求所属的范围：主体、工作区和会话。
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct AskScope {
    /// 发起请求的主体。
    pub subject: String,
    /// Workspace boundary.
    pub workspace: Option<String>,
    /// Session boundary.
    pub session: Option<String>,
    /// 发起请求时会话的工作目录；查不到时为空。
    pub directory: Option<std::path::PathBuf>,
}

/// Immutable association with the applicant's operation.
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
    /// 可选的长期授权计划，由服务端生成。
    /// 目前由工具询问处理器按本次调用生成，不从模型输出或未校验的请求字段推导。
    pub always_plan: Option<super::AlwaysAuthorizationPlan>,
    /// 发起询问的代理身份；子代理发起的请求才有。
    ///
    /// 只承担对外事件的路由事实，不参与审批判定。同一代理的身份在 Run 内不变，因此它不影响
    /// 幂等比较的语义。
    pub identity: Option<AgentIdentity>,
    /// 其他插件在创建请求之前通过 `permission-approval/request.will_ask` 补充的扩展数据。
    ///
    /// 审批插件不解释、不修改，只随通知事件原样发出。它不参与幂等比较：重试命中旧请求时沿用
    /// 第一次创建的扩展数据。
    pub extras: BTreeMap<String, Value>,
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

/// 用户的回复决定。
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
    /// Feedback supplied with the reply; rejected operations surface it to the model.
    pub reply_message: Option<String>,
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
    /// 创建时冻结的发起代理身份；公开事件据此把子代理询问路由到主会话。
    pub identity: Option<AgentIdentity>,
    /// 创建时冻结的扩展数据，随通知事件原样发出。
    pub extras: BTreeMap<String, Value>,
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
    /// 请求所属的会话范围。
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
    /// The host cannot durably implement this otherwise recognized choice.
    #[error("approval choice is unsupported by this host")]
    UnsupportedChoice,
    /// 请求不存在。
    #[error("approval request not found")]
    NotFound,
    /// Retry key reused with different semantic input.
    #[error("approval idempotency conflict")]
    IdempotencyConflict,
    /// A different command already finalized the request.
    #[error("approval is already finalized: {0:?}")]
    AlreadyFinalized(AskState),
    /// 请求已经取消或过期，不能再回复。
    #[error("approval request is gone: {0:?}")]
    Gone(AskState),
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

/// SDK HTTP 接口 permission.list 的入参。三个条件都可选，同时给出时取交集；
/// 都不给时返回全部待审批请求。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListPendingPermissionsQuery {
    /// 工作目录。
    pub directory: Option<String>,
    /// 工作空间 ID。
    pub workspace: Option<String>,
    /// 会话标识。
    pub session: Option<String>,
}

/// 待审批请求的状态，固定为 pending。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PendingPermissionStatus {
    /// 等待用户回复。
    #[serde(rename = "pending")]
    Pending,
}

/// SDK HTTP 接口 permission.list 出参里的一条待审批请求。
/// 字段名与接口规格一致，可以直接序列化后返回。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingPermission {
    /// 请求唯一 ID。
    pub id: String,
    /// 所属会话 ID。
    #[serde(rename = "sessionID", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 触发请求的消息 ID。
    // TODO(审批请求来源)：创建请求的入参里没有消息 ID，上游提供后补上。
    #[serde(rename = "messageID", skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// 工具调用 ID。
    #[serde(rename = "callID", skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// 请求标题。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 工具输入参数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<std::collections::BTreeMap<String, Value>>,
    /// 工具名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<Value>,
    /// 匹配模式。
    pub patterns: Vec<Value>,
    /// 请求状态，固定为 pending。
    pub status: PendingPermissionStatus,
    /// 来源 Agent ID，main 表示主会话。
    #[serde(rename = "agent_id", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 来源 Agent 展示名。
    #[serde(rename = "agent_name", skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// 来源 Agent 展示色。
    #[serde(rename = "agent_color", skip_serializing_if = "Option::is_none")]
    pub agent_color: Option<String>,
    /// 是否危险操作。
    #[serde(rename = "is_danger", skip_serializing_if = "Option::is_none")]
    pub is_danger: Option<bool>,
    /// 虚拟工具名。
    #[serde(rename = "virtual_tool", skip_serializing_if = "Option::is_none")]
    pub virtual_tool: Option<String>,
    /// 创建请求时其他插件通过 permission-approval/request.will_ask 补充的扩展数据。
    ///
    /// 与 permission-approval/request.asked 等通知事件携带的 extras 一致，由调用方按同一份
    /// 数据处理列表结果；审批插件不解释、不修改。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub extras: std::collections::BTreeMap<String, Value>,
}

impl PendingPermission {
    /// 由内部保存的请求生成列表里的一条记录。
    pub fn from_view(view: &AskRequestView) -> Self {
        let details = view.presentation.details.as_object();
        let text = |key: &str| {
            details
                .and_then(|d| d.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let agent = details.and_then(|d| d.get("agent"));
        Self {
            id: view.id.clone(),
            // 与 permission.asked 事件使用同一个归属会话，客户端才能把列表条目和事件对应起来。
            session_id: super::routing::routing_session(view).map(str::to_owned),
            message_id: None,
            call_id: text("call_id"),
            title: Some(view.presentation.title.clone()),
            metadata: details
                .and_then(|d| d.get("arguments"))
                .and_then(Value::as_object)
                .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
            permission: details
                .and_then(|d| d.get("tool"))
                .cloned()
                .filter(|value| !value.is_null()),
            patterns: Vec::new(),
            status: PendingPermissionStatus::Pending,
            agent_id: agent
                .and_then(|a| a.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            agent_name: agent
                .and_then(|a| a.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            agent_color: agent
                .and_then(|a| a.get("color"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            is_danger: details
                .and_then(|d| d.get("is_danger"))
                .and_then(Value::as_bool),
            virtual_tool: None,
            extras: view.extras.clone(),
        }
    }
}

/// SDK HTTP 接口 permission.list 的出参。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingPermissions {
    /// 全部待审批请求。
    pub permissions: Vec<PendingPermission>,
}

/// SDK HTTP 接口 permission.reply 的入参。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyPermission {
    /// 权限请求 ID。
    pub request_id: String,
    /// 回复决策；没有传时按拒绝处理。
    // TODO(回复默认值)：规格里 reply 是可选项但没有说明默认值，这里按最安全的拒绝处理。
    pub reply: Option<ReplyChoice>,
    /// 用户反馈文本。
    pub message: Option<String>,
}

/// SDK HTTP 接口返回的状态码：参数或选择无效 400，请求不存在 404，请求已取消或过期 410，
/// 终态或幂等键冲突返回 409，内部问题返回 500。
impl ApprovalError {
    /// 这个错误对应的 HTTP 状态码。
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_) | Self::InvalidChoice | Self::UnsupportedChoice => 400,
            Self::NotFound => 404,
            Self::Gone(_) => 410,
            Self::AlreadyFinalized(_) | Self::IdempotencyConflict => 409,
            Self::CapacityExceeded
            | Self::RandomnessUnavailable
            | Self::Unavailable
            | Self::StoreFailure(_) => 500,
        }
    }
}
