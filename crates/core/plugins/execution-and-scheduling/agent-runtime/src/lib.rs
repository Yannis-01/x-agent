//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_agent_runtime;
pub mod agent_loop;
pub mod application;
pub mod effects;
pub mod plugin;
pub mod recovery;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
