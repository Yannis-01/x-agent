//! `session` 插件的标识与时间戳工具：会话 ID、消息 ID、版本号与 ISO 8601 时间。

use context_management_contracts::session::MessageId;
use core_contracts::SessionId;
use uuid::Uuid;
#[cfg(test)]
use uuid::Variant;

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
    let bytes = legacy_message_id_bytes(session_id, index);
    MessageId(std::str::from_utf8(&bytes).unwrap_or_default().to_owned())
}

/// 与 [`legacy_message_id`] 相同的 UUID 文本，直接写入定长栈缓冲，冷启动免字符串分配。
pub fn legacy_message_id_bytes(session_id: &SessionId, index: usize) -> [u8; 36] {
    const PREFIX: &[u8] = b"codeagent.message-id.v1\0";
    let mut digits = [0_u8; 20];
    let mut value = index;
    let mut digit_len = 0_usize;
    loop {
        digits[digit_len] = b'0' + (value % 10) as u8;
        digit_len += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let session = session_id.as_str().as_bytes();
    let total = PREFIX.len() + session.len() + 1 + digit_len;
    let mut stack = [0_u8; 128];
    let digest = if total <= stack.len() {
        stack[..PREFIX.len()].copy_from_slice(PREFIX);
        let mut at = PREFIX.len();
        stack[at..at + session.len()].copy_from_slice(session);
        at += session.len();
        stack[at] = 0;
        at += 1;
        for position in 0..digit_len {
            stack[at + position] = digits[digit_len - 1 - position];
        }
        ring::digest::digest(&ring::digest::SHA256, &stack[..total])
    } else {
        let mut input = Vec::with_capacity(total);
        input.extend_from_slice(PREFIX);
        input.extend_from_slice(session);
        input.push(0);
        for position in 0..digit_len {
            input.push(digits[digit_len - 1 - position]);
        }
        ring::digest::digest(&ring::digest::SHA256, &input)
    };
    let bytes = digest.as_ref();
    let mut raw = [0_u8; 16];
    raw.copy_from_slice(&bytes[..16]);
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    format_uuid_bytes(&raw)
}

/// 小写带连字符 UUID 文本；与 `Uuid::to_string()` 输出一致。
pub(crate) fn format_uuid(bytes: &[u8; 16]) -> String {
    String::from_utf8_lossy(&format_uuid_bytes(bytes)).into_owned()
}

pub(crate) fn format_uuid_bytes(bytes: &[u8; 16]) -> [u8; 36] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0_u8; 36];
    let mut at = 0_usize;
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out[at] = b'-';
            at += 1;
        }
        out[at] = HEX[(byte >> 4) as usize];
        out[at + 1] = HEX[(byte & 0x0f) as usize];
        at += 2;
    }
    out
}

/// 把 128 位随机数格式化为 UUID v4 文本：版本 4、变体 RFC 4122。
fn uuid_v4(random: u128) -> String {
    let mut bytes = random.to_be_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_uuid(&bytes)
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
