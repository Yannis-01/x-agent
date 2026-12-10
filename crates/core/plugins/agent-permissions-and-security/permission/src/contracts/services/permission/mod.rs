//! 权限模式、检查规则和规则匹配器的 Cordis 查询适配。
#![warn(missing_docs)]
mod additional_directories;
mod check_permission_extension_id;
pub mod events;
pub mod extensions;
pub mod get_permission_check_rules;
pub mod get_permission_mode;
pub mod get_permission_rule_matcher;
mod list_available_permission_modes;
pub mod session_permission_mode;
pub use additional_directories::AdditionalDirectoriesService;
pub use get_permission_check_rules::CordisGetPermissionCheckRules;
pub use get_permission_mode::CordisGetPermissionMode;
pub use get_permission_rule_matcher::CordisGetPermissionRuleMatcher;
pub use list_available_permission_modes::ListAvailablePermissionModesService;
pub use session_permission_mode::SessionPermissionModeService;
