//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::find("identity_and_credentials")
        .expect("identity_and_credentials is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
