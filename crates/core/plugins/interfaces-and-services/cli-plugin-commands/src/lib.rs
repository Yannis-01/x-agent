//! The plugin commands that adapt to the plugin management services.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, PLUGIN_CHECK_GROUP_ID, PluginCheckHostPlugin, PluginCommandGroupPlugin,
};
pub use port::{PackageCheck, PluginCheckBackend, PluginCheckRun, PluginCheckService};
