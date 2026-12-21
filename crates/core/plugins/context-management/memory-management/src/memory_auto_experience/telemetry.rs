//! Structured telemetry for experience extraction.
//!
//! TODO(memory-phase3-external: 结构化 observability writeStructuredEvent 端口缺失)：
//! 设计依据《详细设计-内核-上下文-记忆管理-记忆治理与生成.md》3.1.6.7（cac_experience_extract_complete /
//! cac_experience_extract_error 遥测）；当前以 tracing 固定事件名/字段等价承载。解除阻塞需
//! observability-service-contracts 提供通用结构化事件端口后替换 emit 逻辑。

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
    tracing::warn!(
        target: "codeagent_memory_auto_experience",
        session_id_hash = telemetry.session_id_hash,
        stage = telemetry.stage,
        error_kind = telemetry.error_kind,
        "cac_experience_extract_error"
    );
}
