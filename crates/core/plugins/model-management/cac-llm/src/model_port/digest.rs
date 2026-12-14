//! 模型端口适配的确定性摘要助手。
//!
//! 对齐 contract_freeze.md 3.3 行163 的候选目标信封（candidate_pending_freeze，
//! 冻结需评审）：结构化 DTO 先组成 `{domain,schema_version,payload}` 对象，
//! 按 RFC 8785 规范化 JSON（对象键排序、紧凑分隔符、UTF-8）后以 SHA-256
//! 计算；与 agent-kernel 参考摘要模块算法一致。原始字节使用精确字节序列
//! 的 SHA-256，不做转码（行164）。完整 JCS 浮点处理待契约冻结；本适配的
//! 投影只含整数、字符串、布尔与 null，serde 数字格式化在此范围内精确。

use core_contracts::agent_kernel::{Digest, DigestAlgorithm, KernelError, KernelErrorCode};
use sha2::{Digest as _, Sha256};

/// 冻结语义模型请求的摘要域（候选，待契约冻结）。
pub const MODEL_REQUEST_DOMAIN: &str = "agent_kernel.model_request.v1";

/// 无 DTO schema_version 字段的摘要所用候选默认信封 schema_version
/// （候选 1，待契约冻结）；DTO 自带 schema_version 时必须用其自身值。
/// 与 agent-kernel 摘要模块的 CANDIDATE_SCHEMA_VERSION 保持一致。
pub const CANDIDATE_SCHEMA_VERSION: u32 = 1;

/// 输入字节的小写十六进制 SHA-256。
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

/// 最终编码字节的原始摘要（不做字符转码）。
pub fn raw_bytes_digest(bytes: &[u8]) -> Result<Digest, KernelError> {
    Digest::new(DigestAlgorithm::Sha256, sha256_hex(bytes))
}

/// 规范化 JSON 文本：对象键排序、紧凑分隔符。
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

/// 稳定域内的 DTO 摘要，对齐候选目标信封 `{domain,schema_version,payload}`
/// （contract_freeze.md 3.3 行163，candidate_pending_freeze）：组成信封对象→
/// RFC 8785 规范化 JSON→对规范化 UTF-8 字节计算 SHA-256。域绑定在被哈希的
/// 信封内部，禁止跨域比较；重复键/NaN/Infinity/非 JSON/整数溢出无法进入
/// serde_json::Value，在解析边界拒绝。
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
