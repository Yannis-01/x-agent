//! Deterministic digest helpers of the in-memory reference RunStore.
//!
//! Aligned to the CANDIDATE target envelope of contract_freeze.md 3.3 (line
//! 163) and ports.md 5.1: a structured DTO digest first composes the object
//! `{domain, schema_version, payload}`, canonicalizes it as RFC 8785 JSON
//! (sorted object keys, compact separators, UTF-8) and hashes the canonical
//! bytes with SHA-256. This alignment is candidate_pending_freeze; freezing
//! requires contract review. The DTO surface only contains integers, strings,
//! booleans and null, so serde's number formatting is exact here; full JCS
//! float handling stays pending contract freeze. Raw byte digests remain
//! SHA-256 over the exact byte sequence (contract_freeze.md 3.3 line 164).

use agent_core_spec::agent_kernel::{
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

/// Candidate default envelope schema_version for digests whose payload has no
/// DTO schema_version field (fact payloads, tool outcomes, control/host state
/// projections). Documented candidate value pending contract freeze; DTOs that
/// carry schema_version must use their own value instead.
pub const CANDIDATE_SCHEMA_VERSION: u32 = 1;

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
                KernelError::new(
                    KernelErrorCode::Internal,
                    "canonical scalar encoding failed",
                )
            })?;
            out.push_str(&text);
        }
    }
    Ok(())
}

/// Digest of one DTO in a stable domain, aligned to the candidate target
/// envelope `{domain, schema_version, payload}` (contract_freeze.md 3.3 line
/// 163, candidate_pending_freeze): compose the envelope object, canonicalize it
/// as RFC 8785 JSON and SHA-256 the canonical UTF-8 bytes. Different domains
/// must never be compared across domains; the domain is bound inside the
/// hashed envelope. Duplicate keys, NaN/Infinity, non-JSON values and integer
/// overflow cannot enter a serde_json::Value and are rejected at the parse
/// boundary.
pub fn domain_digest(
    domain: &str,
    schema_version: u32,
    payload: &serde_json::Value,
) -> Result<Digest, KernelError> {
    let envelope = serde_json::json!({
        "domain": domain,
        "schema_version": schema_version,
        "payload": payload,
    });
    let canonical = canonical_json(&envelope)?;
    Digest::new(
        DigestAlgorithm::Sha256Rfc8785,
        sha256_hex(canonical.as_bytes()),
    )
}

fn dto_digest(
    domain: &str,
    schema_version: u32,
    value: &impl serde::Serialize,
) -> Result<Digest, KernelError> {
    let projection = serde_json::to_value(value)
        .map_err(|_| KernelError::new(KernelErrorCode::Internal, "digest projection failed"))?;
    domain_digest(domain, schema_version, &projection)
}

/// Digest of the immutable RunBinding; admitted once and compared on every write.
/// The envelope schema_version is the RunBinding DTO's own schema_version.
pub fn run_binding_digest(binding: &RunBinding) -> Result<Digest, KernelError> {
    dto_digest(RUN_BINDING_DOMAIN, binding.schema_version, binding)
}

/// Digest of a durable fact payload in its internal fact domain. DurableFact
/// carries no schema_version field; the envelope uses the documented candidate
/// default (CANDIDATE_SCHEMA_VERSION) pending contract freeze.
pub fn fact_payload_digest(payload: &DurableFact) -> Result<Digest, KernelError> {
    dto_digest(FACT_PAYLOAD_DOMAIN, CANDIDATE_SCHEMA_VERSION, payload)
}

/// Digest of a durable tool outcome in the agent_kernel.tool_outcome.v1 domain.
/// ToolOutcome carries no schema_version field; the envelope uses the documented
/// candidate default (CANDIDATE_SCHEMA_VERSION) pending contract freeze.
pub fn tool_outcome_digest(outcome: &ToolOutcome) -> Result<Digest, KernelError> {
    dto_digest(TOOL_OUTCOME_DOMAIN, CANDIDATE_SCHEMA_VERSION, outcome)
}
