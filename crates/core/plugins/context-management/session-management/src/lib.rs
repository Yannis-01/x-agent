//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_session_management;
pub mod plugin;
pub mod sessions;
pub mod storage;
pub mod turn_storage;

pub mod settings;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
