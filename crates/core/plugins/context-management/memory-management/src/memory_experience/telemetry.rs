//! Structured telemetry for experience retrieval and prefetch.

use std::hash::{Hash, Hasher};

use context_management_contracts::memory::RetrievalResult;

/// Telemetry fields for `cac_experience_retrieve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceRetrieveTelemetry {
    /// Number of returned experiences.
    pub result_count: usize,
    /// Whether the result is empty.
    pub is_empty: bool,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Exit reason code 0-6.
    pub exit_reason: u8,
}

/// Telemetry fields for `cac_experience_prefetch_collected`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperiencePrefetchCollectedTelemetry {
    /// Stable hash of the session id (plain ids are not logged).
    pub session_id_hash: u64,
    /// Number of collected attachments.
    pub count: usize,
    /// Delay in milliseconds from prefetch start to collection.
    pub duration_ms: u64,
}

/// Build telemetry fields for one retrieval result.
pub fn retrieve_telemetry(
    result: &RetrievalResult,
    duration_ms: u64,
) -> ExperienceRetrieveTelemetry {
    ExperienceRetrieveTelemetry {
        result_count: result.experiences.len(),
        is_empty: result.is_empty,
        duration_ms,
        exit_reason: result.exit_reason.code(),
    }
}

/// Emit the structured `cac_experience_retrieve` telemetry log.
pub fn emit_retrieve_telemetry(result: &RetrievalResult, duration_ms: u64) {
    let telemetry = retrieve_telemetry(result, duration_ms);
    agent_telemetry::event!(Info, "cac_experience_retrieve");
    tracing::info!(
        target: "codeagent_memory_experience",
        result_count = telemetry.result_count,
        is_empty = telemetry.is_empty,
        duration_ms = telemetry.duration_ms,
        exit_reason = telemetry.exit_reason,
        "cac_experience_retrieve"
    );
}

fn hash_session_id(session_id: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    session_id.hash(&mut hasher);
    hasher.finish()
}

/// Build telemetry fields for prefetch collection.
pub fn prefetch_collected_telemetry(
    session_id: &str,
    count: usize,
    duration_ms: u64,
) -> ExperiencePrefetchCollectedTelemetry {
    ExperiencePrefetchCollectedTelemetry {
        session_id_hash: hash_session_id(session_id),
        count,
        duration_ms,
    }
}

/// Emit the structured `cac_experience_prefetch_collected` telemetry log.
pub fn emit_prefetch_collected_telemetry(session_id: &str, count: usize, duration_ms: u64) {
    let telemetry = prefetch_collected_telemetry(session_id, count, duration_ms);
    agent_telemetry::event!(Info, "cac_experience_prefetch_collected");
    tracing::info!(
        target: "codeagent_memory_experience",
        session_id_hash = telemetry.session_id_hash,
        count = telemetry.count,
        duration_ms = telemetry.duration_ms,
        "cac_experience_prefetch_collected"
    );
}
