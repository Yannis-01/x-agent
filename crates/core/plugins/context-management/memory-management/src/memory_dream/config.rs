//! Dream configuration and settings parsing.

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::SettingsValue;
use context_management_contracts::memory::{
    DEFAULT_FORK_IDLE_TIMEOUT_MS, DREAM_TASK_MAX_TURNS, DREAM_TIMEOUT_MS, DreamScheduleConfig,
    HOLDER_STALE_MS,
};

/// Scan throttle interval for session-touch checks (10 minutes).
pub const SESSION_SCAN_THROTTLE_MS: i64 = 600_000_i64;
/// Fork idle timeout for dream consolidation subagents.
pub const DREAM_FORK_TIMEOUT_MS: u64 = 120_000_u64;

/// Runtime configuration snapshot for memory-dream.
#[derive(Debug, Clone, PartialEq)]
pub struct DreamConfig {
    /// Auto-memory master switch.
    pub auto_memory_enabled: bool,
    /// Background dream switch (default false).
    pub auto_dream_enabled: bool,
    /// Remote mode marker.
    pub remote: bool,
    /// Schedule thresholds.
    pub schedule: DreamScheduleConfig,
    /// Lock stale threshold in milliseconds (1 hour).
    pub lock_stale_ms: i64,
    /// Session scan throttle in milliseconds (10 minutes).
    pub scan_throttle_ms: i64,
    /// Dream task timeout in milliseconds (5 minutes).
    pub timeout_ms: u64,
    /// Fork idle timeout.
    pub idle_timeout_ms: i64,
    /// Whether timeout applies (kept for parity with other plugins).
    pub headless: bool,
    /// Progress turn window size.
    pub max_task_turns: usize,
}

impl Default for DreamConfig {
    fn default() -> Self {
        Self {
            auto_memory_enabled: true,
            auto_dream_enabled: false,
            remote: false,
            schedule: DreamScheduleConfig::default(),
            lock_stale_ms: HOLDER_STALE_MS,
            scan_throttle_ms: SESSION_SCAN_THROTTLE_MS,
            timeout_ms: DREAM_TIMEOUT_MS,
            idle_timeout_ms: DEFAULT_FORK_IDLE_TIMEOUT_MS,
            headless: false,
            max_task_turns: DREAM_TASK_MAX_TURNS,
        }
    }
}

/// Apply environment overrides to a config snapshot.
pub fn apply_env_overrides(config: &mut DreamConfig) {
    config.remote = crate::memory_dream::env_access::is_truthy("CODEAGENT3_REMOTE");
    if crate::memory_dream::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
        || crate::memory_dream::env_access::is_truthy("CODEAGENT3_SIMPLE")
        || (config.remote
            && crate::memory_dream::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none())
    {
        config.auto_memory_enabled = false;
    }
    if let Some(timeout) =
        crate::memory_dream::env_access::positive_i64("CODEAGENT3_MEMORY_FORK_IDLE_TIMEOUT_MS")
    {
        config.idle_timeout_ms = timeout;
    }
}

/// Read latest settings from the provider.
pub async fn read_dream_config(
    provider: Option<&SettingsProvider>,
    base: &DreamConfig,
) -> DreamConfig {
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
            .get("autoDreamEnabled")
            .and_then(SettingsValue::as_bool)
        {
            config.auto_dream_enabled = value;
        }
    }
    apply_env_overrides(&mut config);
    config
}
