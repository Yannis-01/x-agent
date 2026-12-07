//! One L2 crate: the task registry service and the model-facing task tools.
extern crate self as codeagent_plugin_task_jobs;

mod descriptor;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
