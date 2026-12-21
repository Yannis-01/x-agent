//! 权限规则的查询、新增、删除与来源模型，以及插件间的规则编辑服务槽。
//!
//! 权限插件实现 [`EditPermissionRules`] 并发布 [`EditPermissionRulesService`]；其他插件只依赖
//! 本 crate，经 Cordis 服务引用调用，不依赖权限插件的实现 crate。会话来源（
//! [`PermissionRuleSource::Session`]）的规则只保存在权限插件内存里，按 [`AddPermissionRuleRequest::session_id`]
//! 隔离，不写入配置文件。

use std::{future::Future, pin::Pin, sync::Arc};

use cordis_plugin_sdk::Service;
use serde::{Deserialize, Serialize};

/// 权限业务异步操作的返回 Future。
pub type PermissionFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, PermissionError>> + Send + 'a>>;

/// 权限业务错误；失败绝不隐含执行许可。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PermissionError {
    /// 输入或描述不合法。
    #[error("invalid permission request: {0}")]
    InvalidRequest(String),
    /// 选中的模式当前不可调用。
    #[error("permission mode is unavailable: {0}")]
    ModeUnavailable(String),
    /// 已存储的模式状态无法被当前实现解释。
    #[error("permission mode state is incompatible")]
    ModeStateIncompatible,
    /// 并发业务事务先提交。
    #[error("permission session state conflict")]
    StateConflict,
    /// 命令键被另一个操作复用。
    #[error("permission command idempotency conflict")]
    IdempotencyConflict,
    /// 配置的策略不可调用。
    #[error("permission policy is unavailable: {0}")]
    PolicyUnavailable(String),
    /// 需要的会话没有打开。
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
    /// 规则匹配器不可调用。
    #[error("rule matcher is unavailable: {0}")]
    MatcherUnavailable(String),
    /// 编译后的数据格式不受支持。
    #[error("rule matcher compiled format is incompatible")]
    MatcherIncompatible,
    /// 两个写入方使用了同一个规则版本。
    #[error("rule revision conflict")]
    RevisionConflict,
    /// 后端或内存分配失败。
    #[error("permission storage failure: {0}")]
    StoreFailure(String),
}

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

/// 权限规则的来源。规则判断只区分“内置”和“用户”两类；用户类各来源合并使用，不按来源覆盖。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum PermissionRuleSource {
    /// 用户全局配置。
    UserSettings,
    /// 附加配置目录。
    AdditionalSettings,
    /// 项目配置。
    ProjectSettings,
    /// 项目本地配置。
    #[default]
    LocalSettings,
    /// 启动参数注入的配置。
    FlagSettings,
    /// 命令行参数。
    CliArg,
    /// 斜杠命令运行时添加。
    Command,
    /// 会话运行时添加。
    Session,
    /// 内置安全规则，不可被用户规则覆盖（拒绝类）。
    Builtin,
}

/// 规则行为，序列化成接口规格里的小写名称。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleBehavior {
    /// 允许。
    Allow,
    /// 拒绝。
    Deny,
    /// 询问。
    Ask,
}

impl From<DecisionVote> for RuleBehavior {
    fn from(vote: DecisionVote) -> Self {
        match vote {
            DecisionVote::Allow => Self::Allow,
            DecisionVote::Deny => Self::Deny,
            DecisionVote::Ask | DecisionVote::Abstain => Self::Ask,
        }
    }
}

impl From<RuleBehavior> for DecisionVote {
    fn from(behavior: RuleBehavior) -> Self {
        match behavior {
            RuleBehavior::Allow => Self::Allow,
            RuleBehavior::Deny => Self::Deny,
            RuleBehavior::Ask => Self::Ask,
        }
    }
}

/// 规则值：工具名加上可选的规则内容。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PermissionRuleValue {
    /// 工具名，例如 `Bash`。
    #[serde(rename = "toolName")]
    pub tool_name: String,
    /// 规则内容，例如 `git status`；工具级规则没有内容。
    #[serde(rename = "ruleContent", skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

impl PermissionRuleValue {
    /// 对应的规则原始字符串：`ToolName` 或 `ToolName(ruleContent)`。
    pub fn raw_rule(&self) -> String {
        match &self.rule_content {
            Some(content) if !content.trim().is_empty() => {
                format!("{}({})", self.tool_name, content)
            }
            _ => self.tool_name.clone(),
        }
    }
}

/// SDK HTTP 接口 permission.rules.add 的入参。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddPermissionRuleRequest {
    /// 规则写入的来源；`Session` 表示只对当前会话生效的内存规则。
    pub source: PermissionRuleSource,
    /// 规则行为。
    pub behavior: RuleBehavior,
    /// 规则值。
    pub rule_value: PermissionRuleValue,
    /// 目标工作目录。
    pub directory: Option<String>,
    /// 目标工作空间 ID，与 directory 二选一，同时传以 directory 为准。
    pub workspace: Option<String>,
    /// 目标会话 ID；来源为 `Session` 时必须提供，规则只保存在内存里。
    pub session_id: Option<String>,
}

/// SDK HTTP 接口 permission.rules.delete 的入参。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletePermissionRuleRequest {
    /// 规则所在的配置来源。
    pub source: PermissionRuleSource,
    /// 规则行为。
    pub behavior: RuleBehavior,
    /// 磁盘上的规则原始字符串，用于精确匹配。
    pub raw_rule_string: String,
    /// 目标工作目录。
    pub directory: Option<String>,
    /// 目标工作空间 ID，与 directory 二选一。
    pub workspace: Option<String>,
    /// 目标会话 ID，含义与新增规则时相同。
    pub session_id: Option<String>,
}

/// SDK HTTP 接口 permission.rules.list 的入参。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListPermissionRulesQuery {
    /// 按行为过滤；为空时返回全部行为。
    pub behavior: Option<RuleBehavior>,
    /// 目标工作目录。
    pub directory: Option<String>,
    /// 目标工作空间 ID，与 directory 二选一。
    pub workspace: Option<String>,
    /// 目标会话 ID；提供时在配置来源的规则之后附上该会话的内存规则。
    pub session_id: Option<String>,
}

/// 一条权限规则，字段与 SDK HTTP 接口的出参一致。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRuleItem {
    /// 规则来源，例如 `userSettings`。
    pub source: String,
    /// 规则行为。
    pub rule_behavior: RuleBehavior,
    /// 规则值。
    pub rule_value: PermissionRuleValue,
    /// 磁盘上的规则原始字符串。
    #[serde(rename = "rawRuleString")]
    pub raw_rule_string: String,
    /// 这个来源的规则是否允许用户修改。
    pub editable: bool,
}

/// SDK HTTP 接口 permission.rules.add 的出参。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AddPermissionRuleReceipt {
    /// 是否添加成功。
    pub success: bool,
    /// 添加后的规则。
    pub rule: PermissionRuleItem,
}

/// 某个配置来源下的三组规则原始字符串。
#[derive(Clone, Debug, Default)]
pub struct RulesOfSource {
    /// 规则来源。
    pub source: PermissionRuleSource,
    /// 允许规则。
    pub allow: Vec<String>,
    /// 拒绝规则。
    pub deny: Vec<String>,
    /// 询问规则。
    pub ask: Vec<String>,
}

/// 规则的查询、新增和删除。写入配置后规则立即参与判断；会话来源只写内存。
pub trait EditPermissionRules: Send + Sync {
    /// 向可编辑来源追加一条规则；来源只读或规则格式错误时返回错误。
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt>;
    /// 从可编辑来源删除一条规则，按原始字符串精确匹配；规则不存在时返回 `RuleNotFound`。
    fn delete_permission_rule(
        &self,
        request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool>;
    /// 查询各配置来源里的规则；提供会话 ID 时附上该会话的内存规则。
    fn list_permission_rules(
        &self,
        query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>>;
    /// 整体替换某个配置来源的三组规则；来源不持久化或不可写时返回错误。
    fn replace_permission_rules(
        &self,
        rules: RulesOfSource,
        directory: Option<String>,
    ) -> PermissionFuture<'_, bool> {
        let _ = (rules, directory);
        Box::pin(async {
            Err(PermissionError::InvalidRequest(
                "source is not writable".into(),
            ))
        })
    }
}

/// 对外提供规则查询、新增和删除的 Cordis 服务槽。
pub struct EditPermissionRulesService(Arc<dyn EditPermissionRules>);

impl EditPermissionRulesService {
    /// 包装规则增删查的业务实现。
    pub fn new(backend: Arc<dyn EditPermissionRules>) -> Self {
        Self(backend)
    }
}

impl Service for EditPermissionRulesService {
    const NAME: &'static str = "codeagent.permission.rule-editing";
}

impl EditPermissionRules for EditPermissionRulesService {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        self.0.add_permission_rule(request)
    }
    fn delete_permission_rule(
        &self,
        request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool> {
        self.0.delete_permission_rule(request)
    }
    fn list_permission_rules(
        &self,
        query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        self.0.list_permission_rules(query)
    }
}
