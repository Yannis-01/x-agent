//! 权限判断（permission evaluate、permission mode、permission rules）与权限审批（permission ask / approval）的公共契约。
//! TODO(契约归属)：按仓库约定，核心插件的公共契约应放在独立仓 CodeAgentContracts 的
//! `authorization-and-approval-contracts` crate 中；该 crate 的发布版本里还没有这些类型，
//! 所以先放在本仓库内，待契约仓库接纳后再整体迁移过去。
#![warn(missing_docs)]
pub mod permission;
pub mod permission_approval;
pub mod permission_rules;
pub mod services;
pub use permission::*;
pub use permission_approval::*;
pub use permission_rules::*;
