//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_sdk_integration;
pub mod edge;
pub mod events;
pub mod notifications;
pub mod plugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
