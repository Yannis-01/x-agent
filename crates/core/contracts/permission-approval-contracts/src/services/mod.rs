//! 权限相关服务的 Cordis 适配：Service 槽、扩展声明和事件。
#![warn(missing_docs)]
pub mod permission;
pub mod permission_approval;
pub mod permission_rules;
pub use permission::*;
pub use permission_approval::*;
pub use permission_rules::*;
