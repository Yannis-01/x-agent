//! `session` 插件的标识与时间戳工具：会话 ID、版本号与 ISO 8601 时间。

use core_contracts::SessionId;
use uuid::Uuid;

/// 当前 crate 版本，写入转录条目的 `version` 字段。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 取 `random` 十六进制表示的前 6 位。左侧补零到至少 16 位，保证任意 `u128`
/// 都能得到 6 个字符（小值如 `0xaa` 得到 `000000`）。
pub fn random_suffix(random: u128) -> String {
    format!("{random:016x}")[..6].to_owned()
}

/// 默认会话 ID：`session-<epoch 毫秒>-<随机 6 位十六进制>`。
pub fn generate_session_id(now_ms: u64, random: u128) -> SessionId {
    SessionId::new(format!("session-{now_ms}-{}", random_suffix(random)))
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
