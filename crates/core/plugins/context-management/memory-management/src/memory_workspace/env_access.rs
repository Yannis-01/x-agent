//! Environment keys consumed by the workspace memory plugin.

use environment_management_contracts::Field;

environment_management_contracts::declare!(
    "memory_management.workspace",
    Field::new("CODEAGENT3_MEMORY_DIR_OVERRIDE")
        .description("Overrides the auto-memory directory without tilde expansion."),
    Field::new("CODEAGENT3_REMOTE_MEMORY_DIR")
        .description("Remote persistent memory base directory."),
    Field::new("CODEAGENT3_DISABLE_AUTO_MEMORY").description("Disables auto memory when truthy."),
    Field::new("CODEAGENT3_SIMPLE").description("Minimal mode; disables auto memory."),
    Field::new("CODEAGENT3_REMOTE").description("Remote mode marker."),
    Field::new("CODEAGENT3_ADDITIONAL_DIRECTORIES_AGENTS_MD")
        .description("Includes additional directory AGENTS.md files."),
    Field::new("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
        .description("Additional memory assets directory."),
    Field::new("CODEAGENT3_DISABLE_AGENTS_MDS").description("Skips AGENTS.md memory collection."),
);

/// Read a non-empty environment value.
pub(crate) fn var(name: &str) -> Option<String> {
    ENVIRONMENT.var(name).ok().filter(|value| !value.is_empty())
}

/// Read a boolean-like environment value. Empty values count as unset.
pub(crate) fn env_bool(name: &str) -> Option<bool> {
    let value = var(name)?;
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Truthy check used by env flags.
pub(crate) fn is_truthy(name: &str) -> bool {
    env_bool(name).unwrap_or(false)
}
