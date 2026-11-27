//! 发行构建嵌入插件签名公钥，随服务端升级轮换。

use codeagent_plugin_extension_management::TrustedKeyRing;
use serde::Deserialize;
use std::io;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseKey {
    key_id: String,
    public_key_hex: String,
}

pub(super) fn build_keys() -> io::Result<TrustedKeyRing> {
    // 未配置公钥的源码构建仍报告清单，但无法信任任何签名。
    parse_keys(option_env!("CODEAGENT_PLUGIN_TRUSTED_KEYS").unwrap_or("[]"))
}

fn parse_keys(json: &str) -> io::Result<TrustedKeyRing> {
    let entries: Vec<ReleaseKey> = serde_json::from_str(json).map_err(|_| invalid_keys())?;
    let mut trust = TrustedKeyRing::default();
    for entry in entries {
        if entry.key_id.trim().is_empty() || trust.contains(&entry.key_id) {
            return Err(invalid_keys());
        }
        let mut bytes = [0; 32];
        hex::decode_to_slice(entry.public_key_hex, &mut bytes).map_err(|_| invalid_keys())?;
        trust
            .insert(entry.key_id, bytes)
            .map_err(|_| invalid_keys())?;
    }
    Ok(trust)
}

fn invalid_keys() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "embedded plugin trust configuration is invalid",
    )
}

#[cfg(test)]
#[path = "../../tests/unit/bin/codeagent-server/plugin_trust/tests.rs"]
mod tests;
