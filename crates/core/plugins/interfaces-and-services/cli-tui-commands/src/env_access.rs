//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT_SERVER_URL"),
    Field::new("CODEAGENT_SERVER_WORKSPACE"),
    Field::new("CODEAGENT_TUI_EXECUTABLE"),
);
