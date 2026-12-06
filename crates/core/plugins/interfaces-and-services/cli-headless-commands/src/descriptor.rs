//! Logical identity of the independent headless command group.

/// The generated Core descriptor for this plugin.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("cli_headless_commands")
        .expect("cli_headless_commands is a built-in plugin");

/// Stable logical identity used by Core.
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
