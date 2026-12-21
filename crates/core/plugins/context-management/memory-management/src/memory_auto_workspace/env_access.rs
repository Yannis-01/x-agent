//! Environment keys consumed by the auto-workspace memory plugin.

use environment_management_contracts::Field;

environment_management_contracts::declare!(
    "memory_management.auto_workspace",
    Field::new("CODEAGENT3_MEMORY_FORK_IDLE_TIMEOUT_MS")
        .description("Idle timeout in milliseconds for headless memory extraction forks."),
    Field::new("CODEAGENT3_MEMORY_DIR_OVERRIDE")
        .description("Overrides the auto-memory directory without tilde expansion."),
    Field::new("CODEAGENT3_REMOTE_MEMORY_DIR")
        .description("Remote persistent memory base directory."),
    Field::new("CODEAGENT3_DISABLE_AUTO_MEMORY").description("Disables auto memory when truthy."),
    Field::new("CODEAGENT3_SIMPLE").description("Minimal mode; disables auto memory."),
    Field::new("CODEAGENT3_REMOTE").description("Remote mode marker."),
);

/// Read a non-empty environment value.
pub(crate) fn var(name: &str) -> Option<String> {
    ENVIRONMENT.var(name).ok().filter(|value| !value.is_empty())
}

/// Truthy environment flag.
pub(crate) fn is_truthy(name: &str) -> bool {
    let Some(value) = var(name) else {
        return false;
    };
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Parse a positive i64 environment override.
pub(crate) fn positive_i64(name: &str) -> Option<i64> {
    let value = var(name)?;
    value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|parsed| *parsed > 0_i64)
}
