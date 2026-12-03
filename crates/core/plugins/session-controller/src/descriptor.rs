//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("session_controller")
        .expect("session_controller is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
