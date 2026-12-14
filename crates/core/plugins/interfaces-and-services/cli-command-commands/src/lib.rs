//! The CodeAgent `command` command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, CommandCommandGroupPlugin, CommandHostPlugin, Factory};
pub use port::{CommandBackend, CommandLease, CommandOpen, CommandService};
