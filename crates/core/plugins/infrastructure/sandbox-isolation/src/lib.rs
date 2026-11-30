//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_sandbox_isolation;
pub mod executor;
pub mod plugin;
pub mod wasm_host;
pub mod worker_host;

pub mod settings;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
