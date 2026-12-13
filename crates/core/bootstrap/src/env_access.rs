//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    "bootstrap",
    Field::new("CODEAGENT3_CONFIG_DIR"),
    Field::new("CODEAGENT_TUI_EXECUTABLE"),
    Field::new("DBUS_SESSION_BUS_ADDRESS"),
    Field::new("ENABLE_LSP_TOOL"),
    Field::new("HOME"),
    Field::new("LOCALAPPDATA"),
    Field::new("PATH"),
    Field::new("SystemRoot"),
    Field::new("XDG_CONFIG_HOME"),
    Field::new("XDG_DATA_HOME"),
    Field::new("XDG_RUNTIME_DIR"),
);
