use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use permission_contracts::{DecisionVote, PermissionError, PermissionFuture};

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
