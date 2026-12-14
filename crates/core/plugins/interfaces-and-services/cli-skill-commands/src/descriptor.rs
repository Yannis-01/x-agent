//! Logical identity of the skills command group.

/// The generated Core descriptor for this plugin.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("cli_skill_commands").expect("cli_skill_commands is a built-in plugin");

/// Stable logical identity used by Core.
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
