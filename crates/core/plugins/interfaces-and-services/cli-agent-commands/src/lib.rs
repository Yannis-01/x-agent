//! The CodeAgent `agents` command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, AgentCommandGroupPlugin, AgentHostPlugin, Factory};
pub use port::{AgentBackend, AgentLease, AgentOpen, AgentService};
