//! 可选的规则检查项：规则加载、有序判断、内存存储和匹配器。
#![warn(missing_docs)]
pub mod builtin_permission_rules;
pub mod edit_permission_rules;
pub mod evaluate_permission_rules;
pub mod load_permission_rules;
pub mod manage_permission_rules;
pub mod match_permission_rules;
pub mod parse_permission_command;
pub mod parse_permission_rules;
pub mod preprocess_permission_command;
pub mod publish_permission_events;
pub use publish_permission_events::rules_updated_event;
pub mod sync_configured_rules;
pub use edit_permission_rules::EditConfiguredPermissionRules;
pub use evaluate_permission_rules::{
    EvaluatePermissionRules, process_rule_scope, workspace_rule_scope,
};
pub use manage_permission_rules::{
    AUTO_MODE_ID, DANGEROUS_ALLOW_PREFIXES, ManagePermissionRules, MemoryRuleStore,
    is_dangerous_allow,
};
pub use match_permission_rules::{
    CommandContent, FilePathContent, GetPermissionRuleMatcherWithDefaults, InputFieldEquals,
    ToolNameEquals,
};
pub use sync_configured_rules::{SyncConfiguredPermissionRules, is_project_settings_source};
