//! Deterministic digest helpers of the AgentKernel ToolPort adapter.
//!
//! Aligned to the CANDIDATE target envelope of contract_freeze.md 3.3 (line
//! 163): a structured digest first composes `{domain, schema_version, payload}`,
//! canonicalizes it as RFC 8785 JSON (sorted object keys, compact separators,
//! UTF-8) and hashes the canonical bytes with SHA-256, matching the PR-4
//! RunStore digest module algorithm. This alignment is candidate_pending_freeze;
//! freezing requires contract review. The domains below are adapter-local
//! candidates pending contract freeze; they only need to be consistent across
//! prepare, decide, gate and execute for one call.

use core_contracts::agent_kernel::{Digest, DigestAlgorithm, KernelError, KernelErrorCode};
use sha2::Digest as _;
use sha2::Sha256;

/// Domain tag of the final prepared arguments digest.
pub const TOOL_ARGS_DOMAIN: &str = "agent_kernel.tool_args.v1";
/// Domain tag of the fixed tool binding digest.
pub const TOOL_BINDING_DOMAIN: &str = "agent_kernel.tool_binding.v1";
/// Domain tag of the trustworthy execution receipt digest.
pub const TOOL_RECEIPT_DOMAIN: &str = "agent_kernel.tool_receipt.v1";
/// Domain tag of the fixed tool catalog digest.
pub const TOOL_CATALOG_DOMAIN: &str = "agent_kernel.tool_catalog.v1";

/// Candidate default envelope schema_version for the tool port projections
/// (final arguments, tool binding, catalog, receipt), which carry no DTO
/// schema_version field. Documented candidate value pending contract freeze;
/// must stay consistent with the agent-kernel digest module's
/// CANDIDATE_SCHEMA_VERSION.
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

/// Digest of one value in a stable domain, aligned to the candidate target
/// envelope `{domain, schema_version, payload}` (contract_freeze.md 3.3 line
/// 163, candidate_pending_freeze): compose the envelope object, canonicalize it
/// as RFC 8785 JSON and SHA-256 the canonical UTF-8 bytes. The domain is bound
/// inside the hashed envelope; digests must never be compared across domains.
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

/// Digest of the final prepared arguments. The arguments projection carries no
/// DTO schema_version; the envelope uses the documented candidate default.
pub fn args_digest(final_args: &serde_json::Value) -> Result<Digest, KernelError> {
    domain_digest(TOOL_ARGS_DOMAIN, CANDIDATE_SCHEMA_VERSION, final_args)
}

/// Digest of the fixed tool binding: name, description and input schema. The
/// binding is frozen for the Run catalog; a schema or identity change yields a
/// different digest and therefore requires re-prepare and re-decide.
pub fn tool_binding_digest(
    tool_name: &str,
    description: &str,
    input_schema: &serde_json::Value,
) -> Result<Digest, KernelError> {
    let value = serde_json::json!({
        "tool_name": tool_name,
        "description": description,
        "input_schema": input_schema,
    });
    domain_digest(TOOL_BINDING_DOMAIN, CANDIDATE_SCHEMA_VERSION, &value)
}

/// Digest of the fixed tool catalog projection (candidate default schema_version).
pub fn catalog_digest(tools: &serde_json::Value) -> Result<Digest, KernelError> {
    domain_digest(TOOL_CATALOG_DOMAIN, CANDIDATE_SCHEMA_VERSION, tools)
}

/// Digest of a trustworthy receipt over its identity and proven outcome.
pub fn receipt_digest(
    call_id: &str,
    permit_id: &str,
    receipt_id: &str,
    outcome: &serde_json::Value,
) -> Result<Digest, KernelError> {
    let value = serde_json::json!({
        "call_id": call_id,
        "permit_id": permit_id,
        "receipt_id": receipt_id,
        "outcome": outcome,
    });
    domain_digest(TOOL_RECEIPT_DOMAIN, CANDIDATE_SCHEMA_VERSION, &value)
}
