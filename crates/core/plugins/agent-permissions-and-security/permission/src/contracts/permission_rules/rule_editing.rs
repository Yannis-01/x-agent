//! 二期：权限规则的查询、新增和删除，入参出参与 SDK HTTP 接口 permission.rules.* 的规格一致。
use super::PermissionRuleSource;
use crate::contracts::permission::{DecisionVote, PermissionError, PermissionFuture};
use serde::{Deserialize, Serialize};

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
    /// 规则写入的来源：配置来源只能是可编辑的来源；`Session` 表示只对当前会话生效的内存规则。
    pub source: PermissionRuleSource,
    /// 规则行为。
    pub behavior: RuleBehavior,
    /// 规则值。
    pub rule_value: PermissionRuleValue,
    /// 目标工作目录。
    // TODO(默认工作目录)：规格要求 directory 为空时取当前会话的工作目录，但接口里没有会话信息，
    // 目前退回默认工作目录；待确认如何获知“当前会话”。
    pub directory: Option<String>,
    /// 目标工作空间 ID，与 directory 二选一，同时传以 directory 为准。
    // TODO(workspace 反查)：目前没有按工作空间 ID 反查工作目录的方法，只传 workspace 时使用默认工作目录。
    pub workspace: Option<String>,
    /// 目标会话的 ID。来源为 `Session` 时必须提供，规则只保存在内存里，会话结束后清除；
    /// 其他来源不能提供。只供插件之间调用，SDK HTTP 接口不提供这个字段。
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
    /// 目标会话的 ID，含义与新增规则时相同。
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
    /// 目标会话的 ID；提供时在配置来源的规则之后附上该会话的内存规则。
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

/// 规则的查询、新增和删除。写入配置后规则立即参与判断，并发出 permission.rules_updated 事件。
/// 来源为 `Session` 且提供会话 ID 时，规则只保存在内存里并对该会话立即生效，不写入配置。
/// 会话规则只供插件之间调用：SDK HTTP 接口的入参没有会话 ID，外部用户用不到它。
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

pub trait EditPermissionRules: Send + Sync {
    /// 向可编辑来源追加一条规则；来源只读或规则格式错误时返回错误。
    /// 会话规则已经存在时不重复添加；存在但行为不同时改为这次指定的行为。
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt>;
    /// 从可编辑来源删除一条规则，按原始字符串精确匹配；规则不存在时返回 RuleNotFound。
    fn delete_permission_rule(
        &self,
        request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool>;
    /// 查询各配置来源里的规则，可以按行为过滤；提供会话 ID 时附上该会话的内存规则。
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
