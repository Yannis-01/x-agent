//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_DISABLE_EXPERIMENTAL_BETAS"),
    Field::new("ENABLE_TOOL_SEARCH"),
);
