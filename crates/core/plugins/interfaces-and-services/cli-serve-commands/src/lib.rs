//! The `serve` command that starts the local server for SDK launchers.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod server_launch;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, COMMAND_ID, Factory, ServeCommandGroupPlugin, ServerLaunchPlugin};
pub use server_launch::{
    ServerLaunch, ServerLaunchBackend, ServerLaunchError, ServerLaunchService, ServerRun,
};
