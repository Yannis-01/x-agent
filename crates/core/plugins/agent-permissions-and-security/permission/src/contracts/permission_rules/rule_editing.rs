//! 规则编辑契约从 `permission-contracts` 重导出；权限插件只保留兼容路径。
//!
//! 类型与服务槽已经归入共享契约，其他插件可以直接依赖 `permission-contracts`，不需要依赖本插件。

pub use permission_contracts::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, EditPermissionRulesService, ListPermissionRulesQuery, PermissionRuleItem,
    PermissionRuleValue, RuleBehavior, RulesOfSource,
};
