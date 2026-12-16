//! 工具运行时公开领域事件的统一外层：标识按时间有序，时间是 RFC 3339 格式，
//! 来源固定为 agent-runtime（事件定义所在契约）。
//!
//! 外层结构定义在契约仓；这里只负责生成标识和时间，并把它们填进外层。

use agent_runtime_contracts::services::execution_and_scheduling::events::{self, EventEnvelope};
use std::sync::atomic::{AtomicU64, Ordering};

/// 进程内递增的事件序号；同一毫秒内先后生成的标识靠它区分。
static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 为一个业务载荷生成带公开可见性的事件外层。
pub(super) fn public_envelope<P>(
    event_type: impl Into<String>,
    session_id: impl Into<String>,
    properties: P,
) -> EventEnvelope<P> {
    EventEnvelope::new(now_event_id(), event_type, now_rfc3339(), properties)
        .with_source(events::SOURCE)
        .with_session_id(session_id)
        .with_visibility(events::EventVisibility::Public)
}

/// 生成一个按时间有序的事件标识，写成 UUID 的 36 位字符串格式。
///
/// 布局与 UUIDv7 一致：前 48 位是 Unix 纪元起的毫秒数，随后是版本号 7、12 位进程
/// 判别位、变体标记 10，其余 62 位是进程内递增的序号。标识不使用随机数。
///
/// 进程判别位取静态地址的散列：地址空间随机化让不同进程的取值不同，且不引用
/// `std::process` 命名空间（插件边界门禁禁止）。
fn now_event_id() -> String {
    let ms = unix_ms_now();
    let process_bits = process_discriminator();
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1u64 << 62) - 1);
    let high = (u64::try_from(ms).unwrap_or(u64::MAX) << 16) | (0x7 << 12) | process_bits;
    let low = (0b10u64 << 62) | sequence;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0xFFFF_FFFF_FFFF
    )
}

/// 12 位进程判别位：静态变量的运行时地址经斐波那契散列取高位。
fn process_discriminator() -> u64 {
    let address = &EVENT_SEQUENCE as *const _ as usize as u64;
    (address.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) & 0x0FFF
}

/// 当前时间，RFC 3339 的 UTC 格式。
fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn unix_ms_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| passed.as_millis())
        .unwrap_or(0)
}
