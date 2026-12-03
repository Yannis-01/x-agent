//! 二期：按来源增删配置里的权限规则，以及按工作目录查询各来源的规则。
use super::PermissionRuleSource;
use crate::permission::{DecisionVote, PermissionFuture};

/// 一条待增删的规则所在的来源、行为和原始字符串。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditPermissionRuleRequest {
    /// 规则写入或删除的配置来源，只能是用户、项目、项目本地等可编辑来源。
    pub source: PermissionRuleSource,
    /// 规则行为。
    pub behavior: DecisionVote,
    /// 规则原始字符串，例如 `Bash(git status)`。
    pub raw_rule: String,
    /// 配置所属的工作目录；为空时使用默认工作目录。
    pub directory: Option<String>,
}

/// 同一来源下三种行为的规则原始字符串。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionRulesOfSource {
    /// 规则来源。
    pub source: PermissionRuleSource,
    /// 允许规则。
    pub allow: Vec<String>,
    /// 拒绝规则。
    pub deny: Vec<String>,
    /// 询问规则。
    pub ask: Vec<String>,
}

/// 按来源增删配置里的规则。写入配置后规则立即参与判断，并发出 permission.rules_updated 事件。
pub trait EditPermissionRules: Send + Sync {
    /// 向可编辑来源追加一条规则；来源只读或规则格式错误时返回错误。
    fn add_permission_rule(&self, request: EditPermissionRuleRequest) -> PermissionFuture<'_, ()>;
    /// 从可编辑来源删除一条规则，按原始字符串精确匹配；规则不存在时返回 RuleNotFound。
    fn delete_permission_rule(
        &self,
        request: EditPermissionRuleRequest,
    ) -> PermissionFuture<'_, ()>;
    /// 查询指定工作目录下各配置来源里的规则原始字符串。
    fn load_permission_rules(
        &self,
        directory: Option<String>,
    ) -> PermissionFuture<'_, Vec<PermissionRulesOfSource>>;
}
