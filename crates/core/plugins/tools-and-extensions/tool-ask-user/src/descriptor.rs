//! Logical plugin identity; Cordis component service names are not additional plugin IDs.

/// The logical plugin descriptor from the core plugin catalog.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("tool_ask_user").expect("tool_ask_user is a built-in plugin");

/// The logical plugin ID in the catalog; Cordis service names do not replace it.
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
