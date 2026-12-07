//! `session` 插件的标识与时间戳工具：会话 ID、版本号与 ISO 8601 时间。

use core_contracts::SessionId;
use uuid::{Builder, Uuid, Variant, Version};

/// 当前 crate 版本，写入转录条目的 `version` 字段。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 默认会话 ID：UUID v4（设计稿「会话数据管理」：缺省按 randomUUID 生成）。
///
/// 版本位与变体位由本函数固定，调用方只需提供随机数。
pub fn generate_session_id(random: u128) -> SessionId {
    let mut builder = Builder::from_u128(random);
    builder.set_version(Version::Random);
    builder.set_variant(Variant::RFC4122);
    SessionId::new(builder.into_uuid().to_string())
}

/// 当前 UTC 时间的 ISO 8601 表示，毫秒精度，形如 `2026-12-01T08:00:00.123Z`。
pub fn now_iso8601() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 当前时间的 epoch 毫秒数。
pub fn now_epoch_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

/// 新随机数：UUIDv4 的 128 位表示。
pub fn new_random() -> u128 {
    Uuid::new_v4().as_u128()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/ids/tests.rs"]
mod tests;
