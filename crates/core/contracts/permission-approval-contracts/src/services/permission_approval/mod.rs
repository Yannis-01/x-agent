//! Independent Ask approval service and effect declarations.
#![warn(missing_docs)]
pub mod get_permission_approval_handler;
pub mod service;
pub use get_permission_approval_handler::{CordisGetPermissionApprovalHandler, provide_effect};
pub use service::PermissionApprovalService;
