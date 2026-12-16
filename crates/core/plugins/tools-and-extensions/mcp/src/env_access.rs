//! Environment settings consumed by this plugin.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_LOCKED_MCP_SERVERS"),
);
