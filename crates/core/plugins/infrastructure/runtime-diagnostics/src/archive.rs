//! 归档成员固定，仅序列化经过显式投影的诊断信息。

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

pub const MAX_ZIP_BYTES: usize = 128 * 1024;
const DATA: &str = "diagnostics.json";

/// 调用方传入已脱敏的诊断快照；归档格式与成员顺序保持稳定。
pub fn build<T: Serialize>(snapshot: T) -> io::Result<Vec<u8>> {
    let diagnostics = serde_json::to_vec(&snapshot)?;
    let manifest = serde_json::to_vec(&serde_json::json!({
        "format_version": 1,
        "files": [{"name": DATA,"size_bytes": diagnostics.len(),
                    "sha256": hex::encode(Sha256::digest(&diagnostics))}],
    }))?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600);
    for (name, bytes) in [(DATA, diagnostics), ("manifest.json", manifest)] {
        writer.start_file(name, options)?;
        writer.write_all(&bytes)?;
    }
    let bytes = writer.finish()?.into_inner();
    if bytes.len() > MAX_ZIP_BYTES {
        return Err(io::Error::other("diagnostic archive size budget exceeded"));
    }
    Ok(bytes)
}
