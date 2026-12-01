//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_background_jobs;
pub mod background;
pub mod plugin;
pub mod scheduler;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
