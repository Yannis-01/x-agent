//! Logical plugin identity; Cordis component service names are not additional plugin IDs.
/// Built-in catalog record for the optional trace exporter.
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("otel_telemetry").expect("otel_telemetry is a built-in plugin");
/// Stable logical name used for mounting and retiring the exporter.
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
