//! The CodeAgent `mcp` command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, McpCommandGroupPlugin, McpHostPlugin};
pub use port::{McpBackend, McpLease, McpOpen, McpService};
