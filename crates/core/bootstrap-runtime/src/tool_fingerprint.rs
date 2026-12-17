//! 将独立运行时的配置指纹合并为 Turn 所固定的装配身份。

use sha2::{Digest, Sha256};

pub fn compose_fingerprints(wasi: Option<[u8; 32]>, worker: Option<[u8; 32]>) -> Option<[u8; 32]> {
    match (wasi, worker) {
        (Some(wasi), Some(worker)) => {
            // 固定按 WASI、Worker 顺序编码，避免交换运行时后沿用旧身份。
            let mut digest = Sha256::new();
            digest.update(b"codeagent.tool-runtime-configuration.v1\0");
            digest.update(wasi);
            digest.update(worker);
            Some(digest.finalize().into())
        }
        (only, None) | (None, only) => only,
    }
}

#[cfg(test)]
#[path = "../tests/unit/tool_fingerprint/tests.rs"]
mod tests;
