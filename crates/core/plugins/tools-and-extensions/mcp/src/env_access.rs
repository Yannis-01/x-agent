//! Environment settings consumed by this plugin.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_LOCKED_MCP_SERVERS"),
    Field::new("OPENCODE_CONFIG_DIR"),
    Field::new("CODEAGENT3_ADDITIONAL_ASSETS_DIR"),
    Field::new("CODEAGENT3_CONFIG_DIR"),
    Field::new("CODEAGENT3_DYNAMIC_MCP_CONFIG").sensitive(),
    Field::new("CODEAGENT3_STRICT_MCP_CONFIG"),
);
