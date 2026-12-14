//! One L2 crate: the task registry service.
extern crate self as codeagent_plugin_task_jobs;

mod descriptor;
mod http;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use http::HTTP_ROUTES;
pub use plugin::{Activation, Factory};
