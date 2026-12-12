//! Deterministic digest helpers of the in-memory reference RunStore.
//!
//! The candidate contracts fix the digest representation (64 lowercase hex
//! characters) but not yet the exact canonicalization domains. This reference
//! implementation uses RFC 8785-style canonical JSON (sorted object keys,
//! compact separators) over the serde projection of each DTO, prefixed by a
//! stable domain tag. The DTO surface only contains integers, strings,
//! booleans and null, so serde's number formatting is exact here; full JCS
//! float handling stays pending contract freeze.

use core_contracts::agent_kernel::{
    Digest, DigestAlgorithm, DurableFact, KernelError, KernelErrorCode, RunBinding, ToolOutcome,
};
use sha2::Digest as _;
use sha2::Sha256;

/// Domain tag of the immutable RunBinding digest.
pub const RUN_BINDING_DOMAIN: &str = "agent_kernel.run_binding.v1";
/// Domain tag of a durable fact payload digest.
pub const FACT_PAYLOAD_DOMAIN: &str = "agent_kernel.fact_payload.v1";
/// Domain tag of a tool outcome result digest (fixed by the candidate DTO).
pub const TOOL_OUTCOME_DOMAIN: &str = "agent_kernel.tool_outcome.v1";
/// Domain tag of the mirrored grant decision state digest.
pub const GRANT_MIRROR_DOMAIN: &str = "agent_kernel.grant_mirror.v1";

/// Lowercase hexadecimal SHA-256 of the input bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let output = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in output {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Canonical JSON text: sorted object keys, compact separators.
pub fn canonical_json(value: &serde_json::Value) -> Result<String, KernelError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &serde_json::Value, out: &mut String) -> Result<(), KernelError> {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                let key_text = serde_json::to_string(key).map_err(|_| {
                    KernelError::new(KernelErrorCode::Internal, "canonical key encoding failed")
                })?;
                out.push_str(&key_text);
                out.push(':');
                write_canonical(item, out)?;
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        scalar => {
            let text = serde_json::to_string(scalar).map_err(|_| {
                KernelError::new(KernelErrorCode::Internal, "canonical scalar encoding failed")
            })?;
            out.push_str(&text);
        }
    }
    Ok(())
}

/// Digest of one DTO in a stable domain: SHA-256 over domain, a zero byte
/// separator and the canonical JSON projection.
pub fn domain_digest(domain: &str, value: &serde_json::Value) -> Result<Digest, KernelError> {
    let canonical = canonical_json(value)?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(domain.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(canonical.as_bytes());
    Digest::new(DigestAlgorithm::Sha256Rfc8785, sha256_hex(&bytes))
}

fn dto_digest(domain: &str, value: &impl serde::Serialize) -> Result<Digest, KernelError> {
    let projection = serde_json::to_value(value).map_err(|_| {
        KernelError::new(KernelErrorCode::Internal, "digest projection failed")
    })?;
    domain_digest(domain, &projection)
}

/// Digest of the immutable RunBinding; admitted once and compared on every write.
pub fn run_binding_digest(binding: &RunBinding) -> Result<Digest, KernelError> {
    dto_digest(RUN_BINDING_DOMAIN, binding)
}

/// Digest of a durable fact payload in its internal fact domain.
pub fn fact_payload_digest(payload: &DurableFact) -> Result<Digest, KernelError> {
    dto_digest(FACT_PAYLOAD_DOMAIN, payload)
}

/// Digest of a durable tool outcome in the agent_kernel.tool_outcome.v1 domain.
pub fn tool_outcome_digest(outcome: &ToolOutcome) -> Result<Digest, KernelError> {
    dto_digest(TOOL_OUTCOME_DOMAIN, outcome)
}
