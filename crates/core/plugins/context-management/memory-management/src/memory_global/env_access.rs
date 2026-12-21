//! Environment keys consumed by the global memory plugin.

use environment_management_contracts::Field;

environment_management_contracts::declare!(
    "memory_management.global",
    Field::new("CODEAGENT3_REMOTE_MEMORY_DIR")
        .description("Remote persistent memory base directory."),
);

/// Read a non-empty environment value.
pub(crate) fn var(name: &str) -> Option<String> {
    ENVIRONMENT.var(name).ok().filter(|value| !value.is_empty())
}
