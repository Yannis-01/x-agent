//! Structured telemetry for experience extraction.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

fn session_hash(session_id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    session_id.hash(&mut hasher);
    hasher.finish()
}

/// Telemetry fields for `cac_experience_extract_complete`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceExtractCompleteTelemetry {
    pub session_id_hash: u64,
    pub written_count: usize,
}

/// Telemetry fields for `cac_experience_extract_error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceExtractErrorTelemetry {
    pub session_id_hash: u64,
    pub stage: &'static str,
    pub error_kind: &'static str,
}

/// Build completion telemetry fields.
pub fn extract_complete_telemetry(
    session_id: &str,
    written_count: usize,
) -> ExperienceExtractCompleteTelemetry {
    ExperienceExtractCompleteTelemetry {
        session_id_hash: session_hash(session_id),
        written_count,
    }
}

/// Build error telemetry fields.
pub fn extract_error_telemetry(
    session_id: &str,
    stage: &'static str,
    error_kind: &'static str,
) -> ExperienceExtractErrorTelemetry {
    ExperienceExtractErrorTelemetry {
        session_id_hash: session_hash(session_id),
        stage,
        error_kind,
    }
}

/// Emit `cac_experience_extract_complete`.
pub fn emit_extract_complete(session_id: &str, written_count: usize) {
    let telemetry = extract_complete_telemetry(session_id, written_count);
    agent_telemetry::event!(Info, "cac_experience_extract_complete");
    tracing::info!(
        target: "codeagent_memory_auto_experience",
        session_id_hash = telemetry.session_id_hash,
        written_count = telemetry.written_count,
        "cac_experience_extract_complete"
    );
}

/// Emit `cac_experience_extract_error`.
pub fn emit_extract_error(session_id: &str, stage: &'static str, error_kind: &'static str) {
    let telemetry = extract_error_telemetry(session_id, stage, error_kind);
    agent_telemetry::event!(Warn, "cac_experience_extract_error");
    tracing::warn!(
        target: "codeagent_memory_auto_experience",
        session_id_hash = telemetry.session_id_hash,
        stage = telemetry.stage,
        error_kind = telemetry.error_kind,
        "cac_experience_extract_error"
    );
}
