//! Settings parsing and runtime configuration for auto-workspace extraction.

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{
    Document, SettingsNumber, SettingsValue,
};
use context_management_contracts::memory::{DEFAULT_FORK_IDLE_TIMEOUT_MS, GateConfigParams};

/// Runtime configuration snapshot for memory-auto-workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoWorkspaceConfig {
    /// Auto-memory master switch.
    pub auto_memory_enabled: bool,
    /// Extraction top-level switch.
    pub memory_extract_enabled: bool,
    /// Optional `autoMemoryDirectory` settings override.
    pub auto_memory_directory: Option<String>,
    /// Gate parameters.
    pub gate: GateConfigParams,
    /// Headless idle timeout in milliseconds.
    pub idle_timeout_ms: i64,
    /// Whether the process runs headless (applies idle timeout).
    pub headless: bool,
    /// Directory scan timeout budget override (default 2000ms).
    pub scan_timeout_ms: u32,
}

impl Default for AutoWorkspaceConfig {
    fn default() -> Self {
        Self {
            auto_memory_enabled: true,
            memory_extract_enabled: true,
            auto_memory_directory: None,
            gate: GateConfigParams::default(),
            idle_timeout_ms: DEFAULT_FORK_IDLE_TIMEOUT_MS,
            headless: false,
            scan_timeout_ms: context_management_contracts::memory::MEMORY_SCAN_TIMEOUT_MS,
        }
    }
}

fn value_bool(document: &Document, key: &str) -> Option<bool> {
    document.get(key).and_then(SettingsValue::as_bool)
}

fn value_i64(document: &Document, key: &str) -> Option<i64> {
    let number: &SettingsNumber = document.get(key)?.as_number()?;
    number
        .as_str()
        .parse::<i64>()
        .ok()
        .or_else(|| number.as_str().parse::<f64>().ok().map(|v| v as i64))
}

fn value_f64(document: &Document, key: &str) -> Option<f64> {
    let number: &SettingsNumber = document.get(key)?.as_number()?;
    number.as_str().parse::<f64>().ok()
}

fn parse_gate_block(document: &Document, gate: &mut GateConfigParams) {
    let Some(block) = document
        .get("autoMemoryGate")
        .and_then(SettingsValue::as_object)
    else {
        return;
    };
    if let Some(value) = value_bool(block, "adaptiveGateEnabled") {
        gate.adaptive_gate_enabled = value;
    }
    if let Some(value) = value_bool(block, "ordinaryTurnExtractionEnabled") {
        gate.ordinary_turn_extraction_enabled = value;
    }
    if let Some(value) = value_bool(block, "compactHardAttemptEnabled") {
        gate.compact_hard_attempt_enabled = value;
    }
    if let Some(value) = value_i64(block, "cooldownMs") {
        gate.cooldown_ms = value;
    }
    if let Some(value) = value_f64(block, "contextPressureRatio") {
        gate.context_pressure_ratio = value;
    }
    if let Some(value) = value_i64(block, "toolCallsBetweenExtractions") {
        gate.tool_calls_between_extractions = value as i32;
    }
    if let Some(value) = value_i64(block, "compactBarrierTimeoutMs") {
        gate.compact_barrier_timeout_ms = value;
    }
    if let Some(value) = value_f64(block, "normalDeltaRatio") {
        gate.normal_delta_ratio = value;
    }
    if let Some(value) = value_f64(block, "highDeltaRatio") {
        gate.high_delta_ratio = value;
    }
    if let Some(value) = value_i64(block, "normalDeltaTokensCap") {
        gate.normal_delta_tokens_cap = value;
    }
    if let Some(value) = value_i64(block, "highDeltaTokensCap") {
        gate.high_delta_tokens_cap = value;
    }
}

/// Parse top-level and `autoMemoryGate` settings from a document.
pub fn apply_settings_document(document: &Document, config: &mut AutoWorkspaceConfig) {
    if let Some(value) = value_bool(document, "autoMemoryEnabled") {
        config.auto_memory_enabled = value;
    }
    if let Some(value) = value_bool(document, "memoryExtractEnabled") {
        config.memory_extract_enabled = value;
    }
    if let Some(value) = document
        .get("autoMemoryDirectory")
        .and_then(SettingsValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        config.auto_memory_directory = Some(value.to_owned());
    }
    parse_gate_block(document, &mut config.gate);
    if let Some(value) = value_i64(document, "memoryExtractInterval") {
        config.gate.memory_extract_interval = value as i32;
    }
    if let Some(auto_compact_threshold) = value_i64(document, "autoCompactThreshold")
        && auto_compact_threshold > 0_i64
    {
        config.gate.compute_thresholds(auto_compact_threshold);
    } else {
        // Design fallback: when autoCompactThreshold is unavailable, use the
        // absolute caps (20K/40K by default) instead of deriving from 150K.
        config.gate.normal_delta_tokens = config.gate.normal_delta_tokens_cap;
        config.gate.high_delta_tokens = config.gate.high_delta_tokens_cap;
    }
}

/// Apply environment-only auto-memory disable overrides to a config snapshot.
pub fn apply_env_overrides(config: &mut AutoWorkspaceConfig) {
    if crate::memory_auto_workspace::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
        || crate::memory_auto_workspace::env_access::is_truthy("CODEAGENT3_SIMPLE")
        || (crate::memory_auto_workspace::env_access::is_truthy("CODEAGENT3_REMOTE")
            && crate::memory_auto_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
                .is_none())
    {
        config.auto_memory_enabled = false;
    }
    if let Some(timeout) = crate::memory_auto_workspace::env_access::positive_i64(
        "CODEAGENT3_MEMORY_FORK_IDLE_TIMEOUT_MS",
    ) {
        config.idle_timeout_ms = timeout;
    }
}

/// Whether the process is in remote mode without an explicit remote memory base.
pub fn is_remote_without_memory_base() -> bool {
    crate::memory_auto_workspace::env_access::is_truthy("CODEAGENT3_REMOTE")
        && crate::memory_auto_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none()
}

/// Read the latest configuration from the settings provider (user layer).
pub async fn read_workspace_config(
    provider: Option<&SettingsProvider>,
    base: &AutoWorkspaceConfig,
) -> AutoWorkspaceConfig {
    let mut config = base.clone();
    if let Some(provider) = provider
        && let Ok(layer) = provider.read_user().await
        && let Some(document) = layer.values.as_ref()
    {
        apply_settings_document(document, &mut config);
    }
    apply_env_overrides(&mut config);
    config
}
