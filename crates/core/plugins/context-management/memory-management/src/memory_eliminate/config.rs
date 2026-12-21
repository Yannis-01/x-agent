//! Configuration parsing and directory resolution for memory-eliminate.

use std::path::{Path, PathBuf};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{
    Document, SettingsNumber, SettingsValue,
};
use context_management_contracts::memory::EvictionConfig;

fn number_i32(document: &Document, key: &str) -> Option<i32> {
    let value = document.get(key)?;
    let number: &SettingsNumber = value.as_number()?;
    number.as_str().parse::<i32>().ok()
}

/// Parse `autoMemoryEviction` from a settings document; invalid values fall back to defaults.
pub fn parse_eviction_config(document: &Document) -> EvictionConfig {
    let mut config = EvictionConfig::default();
    let Some(block) = document
        .get("autoMemoryEviction")
        .and_then(SettingsValue::as_object)
    else {
        return config;
    };
    if let Some(value) = number_i32(block, "maxAgeDays") {
        config.max_age_days = value;
    }
    if let Some(value) = number_i32(block, "minRecallCount") {
        config.min_recall_count = value;
    }
    if let Some(value) = number_i32(block, "protectionDays") {
        config.protection_days = value;
    }
    if let Some(value) = number_i32(block, "maxFiles") {
        config.max_files = value;
    }
    config.sanitized()
}

/// Read the eviction configuration from the configuration provider (user layer).
pub async fn read_eviction_config(provider: Option<&SettingsProvider>) -> EvictionConfig {
    let Some(provider) = provider else {
        return EvictionConfig::default();
    };
    let Ok(layer) = provider.read_user().await else {
        return EvictionConfig::default();
    };
    layer
        .values
        .as_ref()
        .map(parse_eviction_config)
        .unwrap_or_default()
}

/// Read `autoMemoryEnabled` from the user settings layer.
pub async fn read_auto_memory_setting(provider: Option<&SettingsProvider>) -> Option<bool> {
    let provider = provider?;
    let layer = provider.read_user().await.ok()?;
    layer
        .values
        .as_ref()
        .and_then(|document| document.get("autoMemoryEnabled"))
        .and_then(SettingsValue::as_bool)
}

/// Resolve the auto-memory enable chain: env overrides first, then settings.
pub fn is_auto_memory_enabled(settings_value: Option<bool>) -> bool {
    if crate::memory_eliminate::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
        || crate::memory_eliminate::env_access::is_truthy("CODEAGENT3_SIMPLE")
        || is_remote_without_memory_base()
    {
        return false;
    }
    settings_value.unwrap_or(true)
}

/// Whether the current process is in remote mode without an explicit remote memory base.
pub fn is_remote_without_memory_base() -> bool {
    crate::memory_eliminate::env_access::is_truthy("CODEAGENT3_REMOTE")
        && crate::memory_eliminate::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none()
}

fn canonical_git_root(directory: &str) -> PathBuf {
    let start = PathBuf::from(directory);
    for ancestor in start.ancestors() {
        if ancestor.join(".git").exists() {
            return ancestor.to_path_buf();
        }
    }
    start
}

fn sanitize_project(path: &Path) -> String {
    let mut sanitized: String = path
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        sanitized.push('-');
    }
    sanitized
}

/// Resolve the default auto-memory directory for a workspace directory.
pub fn default_memory_dir(directory: &str) -> String {
    if let Some(override_dir) =
        crate::memory_eliminate::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
    {
        return override_dir;
    }
    let home = std::env::home_dir().unwrap_or_default();
    let base = crate::memory_eliminate::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cac"));
    let root = canonical_git_root(directory);
    base.join("projects")
        .join(sanitize_project(&root))
        .join("memory")
        .to_string_lossy()
        .into_owned()
}
