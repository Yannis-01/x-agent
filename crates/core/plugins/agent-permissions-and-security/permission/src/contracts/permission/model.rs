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
    /// 要删除的额外工作目录不存在。
    #[error("additional working directory not found: {0}")]
    DirectoryNotFound(String),
    /// 额外工作目录来自只能手工编辑的配置来源，不能通过接口删除。
    #[error("additional working directory {1} comes from {0} settings and must be removed there")]
    DirectoryNotRemovable(String, String),
    /// 要添加的额外工作目录路径为空。
    #[error("additional working directory path is empty")]
    EmptyDirectoryPath,
    /// 要添加的额外工作目录不存在或不可访问。
    #[error("Path {0} was not found.")]
    DirectoryPathNotFound(String),
    /// 要添加的额外工作目录不是目录。
    #[error("{0} is not a directory.")]
    NotADirectory(String),
    /// 要添加的目录已经包含在会话现有的某个工作目录之内。
    #[error("{0} is already accessible within the existing working directory {1}.")]
    DirectoryAlreadyInWorkingDirectory(String, String),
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

/// 本次权限判断所属的范围：主体、工作区和会话标识。
/// 由宿主/调用入口传入，scope.session 对应 sessionId。
/// 由工具事件转换而来，scope.session 对应 sessionId。
/// 这里是内部状态作用域，不表示真实事件已经具有这些同名字段。
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct EvaluationScope {
    /// 发起调用的主体。
    pub subject: String,
    /// 可选的工作区标识。
    pub workspace: Option<String>,
    /// 会话标识（sessionId）。
    pub session: String,
    /// 本次调用所属的运行；非运行内发起的调用为 `None`。
    /// 运行级规则（如技能执行期间声明的工具规则）按它隔离，运行结束后失效。
    #[serde(default)]
    pub run: Option<String>,
}

/// 我们定义的本次工具调用资料结构，供权限判断和审批关联使用。
/// “Frozen”表示后续按照捕获的同一份调用资料判断和执行，并非 Rust 的特殊类型。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FrozenToolCall {
    /// 本次调用所属的主体、工作区和会话。
    pub scope: EvaluationScope,
    /// 该调用所属的 Turn 标识；工具事件里没有时为空。
    pub turn_id: String,
    /// 本次工具调用的标识，来自工具事件的调用 ID。
    pub tool_use_id: String,
    /// 捕获的工具名称，来自工具事件。
    pub tool_name: String,
    /// 捕获的工具定义版本；工具事件里目前没有这个信息，记为未知。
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
/// 询问时的展示内容；由审批插件在处理工具询问事件时从调用资料生成。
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
/// 对外的三态判断结果；权限插件把它转换成工具运行时事件的返回值。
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
        /// Stable denial category for downstream consumers; see `permission_contracts`.
        code: Option<String>,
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
impl PermissionError {
    /// 这个错误对应的 HTTP 状态码。
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_)
            | Self::DirectoryNotRemovable(..)
            | Self::EmptyDirectoryPath
            | Self::DirectoryPathNotFound(_)
            | Self::NotADirectory(_)
            | Self::DirectoryAlreadyInWorkingDirectory(..) => 400,
            Self::RuleNotFound(_) | Self::SessionNotFound | Self::DirectoryNotFound(_) => 404,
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
