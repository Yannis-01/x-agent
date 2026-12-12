//! 模型端口适配的确定性摘要助手。
//!
//! 与 agent-kernel 参考 RunStore 的候选约定一致：结构化 DTO 使用
//! RFC 8785 风格规范化 JSON（对象键排序、紧凑分隔符）＋SHA-256，
//! 前缀稳定域标签；原始字节使用精确字节序列的 SHA-256，不做转码。
//! 完整 JCS 浮点处理待契约冻结；本适配的投影只含整数、字符串、
//! 布尔与 null，serde 数字格式化在此范围内精确。

use core_contracts::agent_kernel::{Digest, DigestAlgorithm, KernelError, KernelErrorCode};
use sha2::{Digest as _, Sha256};

/// 冻结语义模型请求的摘要域（候选，待契约冻结）。
pub const MODEL_REQUEST_DOMAIN: &str = "agent_kernel.model_request.v1";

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
                KernelError::new(KernelErrorCode::Internal, "canonical scalar encoding failed")
            })?;
            out.push_str(&text);
        }
    }
    Ok(())
}

/// 稳定域内的 DTO 摘要：SHA-256(域 + 0x00 + 规范化 JSON 投影)。
pub fn domain_digest(domain: &str, value: &serde_json::Value) -> Result<Digest, KernelError> {
    let canonical = canonical_json(value)?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(domain.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(canonical.as_bytes());
    Digest::new(DigestAlgorithm::Sha256Rfc8785, sha256_hex(&bytes))
}
