//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_session_management;
pub mod codeagent;
pub mod plugin;
pub mod sessions;
pub mod storage;
pub mod turn_storage;

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
