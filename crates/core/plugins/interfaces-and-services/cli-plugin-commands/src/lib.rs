//! The plugin commands that adapt to the plugin management services.
#![warn(missing_docs)]

mod descriptor;
mod management;
mod management_port;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, PLUGIN_CHECK_GROUP_ID, PluginCheckHostPlugin, PluginCommandGroupPlugin,
    PluginManagementHostPlugin,
};
pub use management_port::{
    PluginManagementBackend, PluginManagementHost, PluginManagementLease, PluginManagementOpen,
};
pub use port::{PackageCheck, PluginCheckBackend, PluginCheckRun, PluginCheckService};
