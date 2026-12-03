use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, pin::Pin};

/// An object-safe asynchronous permission operation.
pub type PermissionFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, PermissionError>> + Send + 'a>>;

/// Business errors never imply permission to execute.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PermissionError {
    /// An input or descriptor is invalid.
    #[error("invalid permission request: {0}")]
    InvalidRequest(String),
    /// A selected mode cannot currently be called.
    #[error("permission mode is unavailable: {0}")]
    ModeUnavailable(String),
    /// Stored state cannot be interpreted by this mode.
    #[error("permission mode state is incompatible")]
    ModeStateIncompatible,
    /// A concurrent business transaction committed first.
    #[error("permission session state conflict")]
    StateConflict,
    /// A command key was reused for another operation.
    #[error("permission command idempotency conflict")]
    IdempotencyConflict,
    /// A configured policy cannot be called.
    #[error("permission policy is unavailable: {0}")]
    PolicyUnavailable(String),
    /// A required session was not opened.
    #[error("permission session not found")]
    SessionNotFound,
    /// 要删除或修改的规则在配置里不存在。
    #[error("permission rule not found: {0}")]
    RuleNotFound(String),
    /// A matcher cannot be called.
    #[error("rule matcher is unavailable: {0}")]
    MatcherUnavailable(String),
    /// Compiled data has an unsupported format.
    #[error("rule matcher compiled format is incompatible")]
    MatcherIncompatible,
    /// Two writers used the same rule version.
    #[error("rule revision conflict")]
    RevisionConflict,
    /// Backend or allocation failed.
    #[error("permission storage failure: {0}")]
    StoreFailure(String),
}

/// 本次权限判断所属的可信调用上下文：主体、工作区和会话标识。
/// 由宿主/调用入口传入，scope.session 对应 sessionId。
/// TODO(权限请求映射)：确认真实事件的 sessionId 路径，以及主体/工作区由谁提供、如何可信建立。
/// 这里是内部状态作用域，不表示真实事件已经具有这些同名字段。
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct EvaluationScope {
    /// 已认证的调用主体。
    pub subject: String,
    /// 可选的工作区标识。
    pub workspace: Option<String>,
    /// 会话标识（sessionId）。
    pub session: String,
}

/// 我们定义的本次工具调用资料结构，供权限判断和审批关联使用。
/// “Frozen”表示后续按照捕获的同一份调用资料判断和执行，并非 Rust 的特殊类型。
/// TODO(权限请求映射)：这是内部评估资料草案；需根据真实事件核对字段、可选性和类型。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FrozenToolCall {
    /// 本次调用所属的主体、工作区和会话。
    pub scope: EvaluationScope,
    /// 该调用所属的 Turn 标识；TODO(权限请求映射)：确认上游是否提供及其映射。
    pub turn_id: String,
    /// 本次工具调用的标识；TODO(权限请求映射)：确认上游提供何种调用 ID。
    pub tool_use_id: String,
    /// 捕获的工具名称；TODO(权限请求映射)：确认来自事件字段还是工具元数据。
    pub tool_name: String,
    /// 捕获的工具定义版本；TODO(权限请求映射)：确认是否存在，缺失时调整契约。
    pub tool_version: String,
    /// 原始工具参数（JSON 对象）。权限模块从中读取 command、file_path、isReadOnly、resolvedFilePath。
    pub input: Value,
}

/// 模式和策略内部使用的四种判断意见，最终会被合并成对外的三态结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum DecisionVote {
    /// 认为可以允许本次操作。
    Allow,
    /// 认为应当拒绝本次操作。
    Deny,
    /// 认为本次操作需要用户确认。
    Ask,
    /// 没有意见，交由其他参与者补充；最终仍无人决定时转换为 Ask。
    Abstain,
}

/// 某个模式或策略给出的判断意见，以及给出该意见的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VoteWithReason {
    /// 本参与者的判断意见。
    pub vote: DecisionVote,
    /// 供最终结果解释使用的原因。
    pub reason: String,
}

/// Materials for the caller to create a separate approval request.
/// TODO(权限审批衔接)：确认真实事件如何携带这些展示资料；本结构不自动创建 Ask 请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AskDetails {
    /// Confirmation title.
    pub title: String,
    /// Confirmation message.
    pub message: String,
    /// Structured presentation data.
    pub details: Value,
    /// Business reasons.
    pub reasons: Vec<String>,
}

/// Public three-state result; no approval state is owned here.
/// TODO(权限返回映射)：三态业务语义保留，真实 waterfall 的返回包装和错误协议仍待确认。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PermissionDecision {
    /// Execution is allowed.
    Allow {
        /// Business explanations.
        reasons: Vec<String>,
    },
    /// Execution is denied.
    Deny {
        /// Business explanations.
        reasons: Vec<String>,
    },
    /// Caller must obtain a separate approval.
    Ask(AskDetails),
}

/// 路径判断能力，由权限插件提供给各权限模式使用，只回答“路径是否在允许目录内”。
pub trait PermissionPathChecker: Send + Sync {
    /// 判断路径是否在当前会话允许操作的目录范围内。
    fn is_path_in_working_directory(&self, path: &std::path::Path) -> bool;
}
impl std::fmt::Debug for dyn PermissionPathChecker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PermissionPathChecker")
    }
}

/// 本次评估的统一上下文：调用资料、会话权限状态、规则判断结果和路径判断能力。
#[derive(Clone)]
pub struct Evaluation {
    /// 本次调用的资料。
    pub request: FrozenToolCall,
    /// 本次查询得到的完整会话权限状态快照。
    pub session: super::SessionSnapshot,
    /// 规则判断得到的结果 A，供权限模式判断使用。
    pub rule_outcome: DecisionVote,
    /// 当前会话的路径判断能力。
    pub paths: std::sync::Arc<dyn PermissionPathChecker>,
}
impl std::fmt::Debug for Evaluation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Evaluation")
            .field("request", &self.request)
            .field("session", &self.session)
            .field("rule_outcome", &self.rule_outcome)
            .finish()
    }
}

/// SDK HTTP 接口返回的状态码：参数错误 400，找不到 404，其余按 500 处理。
/// 401（未认证）和 403（权限不足）由接口的鉴权层返回，不在权限模块里产生。
impl PermissionError {
    /// 这个错误对应的 HTTP 状态码。
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_) => 400,
            Self::RuleNotFound(_) | Self::SessionNotFound => 404,
            Self::ModeUnavailable(_)
            | Self::ModeStateIncompatible
            | Self::StateConflict
            | Self::IdempotencyConflict
            | Self::PolicyUnavailable(_)
            | Self::MatcherUnavailable(_)
            | Self::MatcherIncompatible
            | Self::RevisionConflict
            | Self::StoreFailure(_) => 500,
        }
    }
}
