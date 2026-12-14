//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_authorization_and_approval;
pub mod approval;
pub mod gateway;
pub mod kernel_policy;
mod http;
pub mod plugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use http::{ApprovalHttpBackend, HTTP_ROUTES, standalone_routes};
pub use plugin::approval::decision::{ApprovalHttpError, ApprovalInputError};
pub use plugin::{Activation, Factory};
