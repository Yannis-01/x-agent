//! Agent Runtime V2 plugin crate.
extern crate self as codeagent_plugin_agent_runtime_v2;

mod descriptor;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
