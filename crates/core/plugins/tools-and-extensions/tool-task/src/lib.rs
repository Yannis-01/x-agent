//! `tool_task` L2 plugin: the model-facing `TaskOutput` and `TaskStop` tools.
//!
//! The tools only depend on the `task_jobs_contracts::TaskJobs` port. The
//! registry implementation and the transport layer stay out of this crate.

extern crate self as codeagent_plugin_tool_task;

mod descriptor;
mod plugin;
mod tools;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, TaskToolConfig, TaskToolPlugin, TaskToolService};
pub use tools::{TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME, TaskTools};
