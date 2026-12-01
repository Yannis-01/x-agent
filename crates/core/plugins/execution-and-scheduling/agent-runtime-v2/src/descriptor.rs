//! Logical plugin identity for Agent Runtime V2.
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

pub const DESCRIPTOR: &LogicalPluginDescriptor = &LogicalPluginDescriptor {
    plugin_id: "agent_runtime_v2",
    domain: "execution-and-scheduling",
    directory: "crates/core/plugins/execution-and-scheduling/agent-runtime-v2",
    crate_name: Some("codeagent_plugin_agent_runtime_v2"),
    delivered: true,
    enterprise: false,
};

pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
