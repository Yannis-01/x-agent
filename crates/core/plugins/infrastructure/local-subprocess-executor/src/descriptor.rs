//! Logical plugin identity; the provider service name remains owned by subprocess-contracts.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    &core_plugin_catalog::find("local_subprocess_executor")
        .expect("local_subprocess_executor is a built-in plugin");
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
