//! Agent Runtime 事件的统一外层构造。
//!
//! 契约仓定义事件信封的数据结构，Runtime 负责在发布时生成标识和时间，并填入来源、会话和
//! 契约声明的可见性。所有 Runtime 事件都通过本模块构造，避免在各发布点重复元数据逻辑。

use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope;
use std::sync::atomic::{AtomicU64, Ordering};

/// 进程内递增的事件序号，用于区分同一毫秒内生成的多个事件标识。
static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 为 Agent Runtime 事件生成带当前标识和时间的信封。
pub(crate) fn now<P>(event_type: impl Into<String>, properties: P) -> EventEnvelope<P> {
    EventEnvelope::new(now_event_id(), event_type, now_rfc3339(), properties)
}

/// 生成带 UUIDv7 布局的事件标识。
fn now_event_id() -> String {
    let milliseconds = unix_ms_now();
    let process_bits = u64::from(std::process::id() & 0x0FFF);
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1_u64 << 62) - 1);
    let high = (u64::try_from(milliseconds).unwrap_or(u64::MAX) << 16) | (0x7 << 12) | process_bits;
    let low = (0b10_u64 << 62) | sequence;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0xFFFF_FFFF_FFFF
    )
}

/// 生成毫秒精度的 UTC RFC 3339 时间。
fn now_rfc3339() -> String {
    format_rfc3339_ms(unix_ms_now())
}

/// 读取当前 Unix 毫秒时间戳。
fn unix_ms_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// 将 Unix 毫秒时间戳格式化为 UTC RFC 3339 字符串。
fn format_rfc3339_ms(unix_ms: u128) -> String {
    const DAY_MS: u128 = 86_400_000;
    let days = unix_ms / DAY_MS;
    let day_ms = unix_ms % DAY_MS;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u128::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_ms / 3_600_000,
        day_ms / 60_000 % 60,
        day_ms / 1_000 % 60,
        day_ms % 1_000
    )
}
