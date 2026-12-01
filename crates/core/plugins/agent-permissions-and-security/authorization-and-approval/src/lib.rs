//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_authorization_and_approval;
pub mod approval;
pub mod gateway;
pub mod plugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, FileAccessPolicyConfig, FileAccessPolicyPlugin};
