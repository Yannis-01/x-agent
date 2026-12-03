//! 权限模式、检查规则和规则匹配器的 Cordis 查询适配。
#![warn(missing_docs)]
mod check_permission_extension_id;
pub mod events;
pub mod extensions;
pub mod get_permission_check_rules;
pub mod get_permission_mode;
pub mod get_permission_rule_matcher;
pub mod session_permission_mode;
pub use get_permission_check_rules::CordisGetPermissionCheckRules;
pub use get_permission_mode::CordisGetPermissionMode;
pub use get_permission_rule_matcher::CordisGetPermissionRuleMatcher;
pub use session_permission_mode::SessionPermissionModeService;
