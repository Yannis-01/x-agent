//! `session` 插件的标识与时间戳工具：会话 ID、消息 ID、版本号与 ISO 8601 时间。

use context_management_contracts::session::MessageId;
use core_contracts::SessionId;
use sha2::{Digest, Sha256};
use uuid::{Builder, Uuid, Variant, Version};

/// 当前 crate 版本，写入转录条目的 `version` 字段。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 默认会话 ID：UUID v4（设计稿「会话数据管理」：缺省按 randomUUID 生成）。
///
/// 版本位与变体位由本函数固定，调用方只需提供随机数。
pub fn generate_session_id(random: u128) -> SessionId {
    SessionId::new(uuid_v4(random))
}

/// 消息 ID：UUID v4；版本位与变体位由本函数固定，调用方只需提供随机数。
///
/// 调用方没有给出消息标识时用它分配。随机 UUID v4 的碰撞概率可以忽略，因此不再按视图
/// 位置枚举去重。
pub fn generate_message_id(random: u128) -> MessageId {
    MessageId(uuid_v4(random))
}

/// 无 `id` 的历史消息的兜底标识：由会话 ID 与消息在视图中的位置派生的 UUID v4 文本。
///
/// 恢复时不能取随机数：同一份转录每次恢复都要得到同一个标识，历史记录里引用该消息的检查点、
/// 回滚点与文件备份效果才会继续命中。摘要输入带会话 ID 与位置，因此同一会话内不同记录不会
/// 重号，不同会话之间也不会串号。
pub fn legacy_message_id(session_id: &SessionId, index: usize) -> MessageId {
    let mut hasher = Sha256::new();
    hasher.update(b"codeagent.message-id.v1\0");
    hasher.update(session_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(index.to_string().as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    MessageId(uuid_v4(u128::from_be_bytes(bytes)))
}

/// 把 128 位随机数格式化为 UUID v4 文本：版本 4、变体 RFC 4122。
fn uuid_v4(random: u128) -> String {
    let mut builder = Builder::from_u128(random);
    builder.set_version(Version::Random);
    builder.set_variant(Variant::RFC4122);
    builder.into_uuid().to_string()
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
