//! Environment settings consumed by this plugin.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("ACP_PERMISSION_MODE"),
    Field::new("CODEAGENT3_ACP_ALLOW_BYPASS_PERMISSIONS"),
    Field::new("CODEAGENT3_ACP_ADD_DIRS"),
    Field::new("CODEAGENT3_ACP_SUBAGENT_CHANNEL"),
);
