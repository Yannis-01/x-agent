//! Configuration for auto-experience extraction.

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::SettingsValue;
use context_management_contracts::memory::{DEFAULT_FORK_IDLE_TIMEOUT_MS, MAX_TRAILING_RUNS};

/// Runtime configuration snapshot for memory-auto-experience.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoExperienceConfig {
    /// Auto-memory master switch.
    pub auto_memory_enabled: bool,
    /// Experience feature switch.
    pub experience_enabled: bool,
    /// Optional `autoMemoryDirectory` settings override.
    pub auto_memory_directory: Option<String>,
    /// Headless idle timeout in milliseconds.
    pub idle_timeout_ms: i64,
    /// Whether idle timeout applies (headless mode).
    pub headless: bool,
    /// Trailing run cap.
    pub max_trailing_runs: u32,
}

impl Default for AutoExperienceConfig {
    fn default() -> Self {
        Self {
            auto_memory_enabled: true,
            experience_enabled: true,
            auto_memory_directory: None,
            idle_timeout_ms: DEFAULT_FORK_IDLE_TIMEOUT_MS,
            headless: false,
            max_trailing_runs: MAX_TRAILING_RUNS,
        }
    }
}

/// Apply environment disable chain and timeout override.
pub fn apply_env_overrides(config: &mut AutoExperienceConfig) {
    if crate::memory_auto_experience::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
        || crate::memory_auto_experience::env_access::is_truthy("CODEAGENT3_SIMPLE")
        || (crate::memory_auto_experience::env_access::is_truthy("CODEAGENT3_REMOTE")
            && crate::memory_auto_experience::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
                .is_none())
    {
        config.auto_memory_enabled = false;
    }
    if let Some(timeout) = crate::memory_auto_experience::env_access::positive_i64(
        "CODEAGENT3_MEMORY_FORK_IDLE_TIMEOUT_MS",
    ) {
        config.idle_timeout_ms = timeout;
    }
    if !config.auto_memory_enabled {
        config.experience_enabled = false;
    }
}

/// Read the latest configuration from the settings provider (user layer).
pub async fn read_auto_experience_config(
    provider: Option<&SettingsProvider>,
    base: &AutoExperienceConfig,
) -> AutoExperienceConfig {
    let mut config = base.clone();
    if let Some(provider) = provider
        && let Ok(layer) = provider.read_user().await
        && let Some(document) = layer.values.as_ref()
    {
        if let Some(value) = document
            .get("autoMemoryEnabled")
            .and_then(SettingsValue::as_bool)
        {
            config.auto_memory_enabled = value;
        }
        if let Some(value) = document
            .get("experienceEnabled")
            .and_then(SettingsValue::as_bool)
        {
            config.experience_enabled = value;
        }
        if let Some(value) = document
            .get("autoMemoryDirectory")
            .and_then(SettingsValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            config.auto_memory_directory = Some(value.to_owned());
        }
    }
    apply_env_overrides(&mut config);
    config
}
