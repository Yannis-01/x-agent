//! Deterministic digest helpers of the AgentKernel ToolPort adapter.
//!
//! The candidate contracts fix the digest representation (64 lowercase hex
//! characters) but not yet the exact canonicalization domains. This adapter
//! uses RFC 8785-style canonical JSON (sorted object keys, compact separators)
//! over the serde projection of each value, prefixed by a stable domain tag,
//! matching the convention of the PR-4 RunStore digest module. The domains
//! below are adapter-local candidates pending contract freeze; they only need
//! to be consistent across prepare, decide, gate and execute for one call.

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

/// Digest of one value in a stable domain: SHA-256 over domain, a zero byte
/// separator and the canonical JSON projection.
pub fn domain_digest(domain: &str, value: &serde_json::Value) -> Result<Digest, KernelError> {
    let canonical = canonical_json(value)?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(domain.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(canonical.as_bytes());
    Digest::new(DigestAlgorithm::Sha256Rfc8785, sha256_hex(&bytes))
}

/// Digest of the final prepared arguments.
pub fn args_digest(final_args: &serde_json::Value) -> Result<Digest, KernelError> {
    domain_digest(TOOL_ARGS_DOMAIN, final_args)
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
    domain_digest(TOOL_BINDING_DOMAIN, &value)
}

/// Digest of the fixed tool catalog projection.
pub fn catalog_digest(tools: &serde_json::Value) -> Result<Digest, KernelError> {
    domain_digest(TOOL_CATALOG_DOMAIN, tools)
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
    domain_digest(TOOL_RECEIPT_DOMAIN, &value)
}
