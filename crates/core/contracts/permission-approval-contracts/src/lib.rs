//! 权限判断（permission evaluate、permission mode、permission rules）与权限审批（permission ask / approval）的公共契约。
//! 权限与审批属于业务插件，按仓库约定，它的契约放在本仓库的
//! `crates/core/contracts/permission-approval-contracts/`，由权限插件、审批插件和直接使用方依赖，
//! 不进入独立契约仓 CodeAgentContracts。
#![warn(missing_docs)]
pub mod permission;
pub mod permission_approval;
pub mod permission_rules;
pub mod services;
pub use permission::*;
pub use permission_approval::*;
pub use permission_rules::*;
