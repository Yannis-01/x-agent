//! 为 hook-management 发布的事件生成标准外层：UUIDv7 布局标识、RFC3339 毫秒时间、
//! source 固定 hook-management、会话写入 session_id。
//!
//! 两条 `session.hook_*` 通知事件是对外事件：可见性固定 Public（发布方不可改变），
//! 注册器映射据此转发给发布器落账。
use core_domain_events::{EventEnvelope, EventVisibility};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const SOURCE: &str = "hook-management";

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// 进程内唯一种子：插件层禁用 std::process，用启动时刻纳秒低 12 位代替 pid 参与 UUID 布局。
static PROCESS_SEED: OnceLock<u64> = OnceLock::new();

pub(crate) fn envelope<P>(
    event_type: impl Into<String>,
    session_id: impl Into<String>,
    properties: P,
) -> EventEnvelope<P> {
    EventEnvelope::new(now_event_id(), event_type, now_rfc3339(), properties)
        .with_visibility(EventVisibility::Public)
        .with_source(SOURCE)
        .with_session_id(session_id)
}

fn now_event_id() -> String {
    let ms = unix_ms_now();
    let seed = *PROCESS_SEED.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|passed| u64::try_from(passed.subsec_nanos()).unwrap_or(0) & 0x0FFF)
            .unwrap_or(0)
    });
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1u64 << 62) - 1);
    let high = (u64::try_from(ms).unwrap_or(u64::MAX) << 16) | (0x7 << 12) | seed;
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

fn now_rfc3339() -> String {
    format_rfc3339_ms(unix_ms_now())
}

fn unix_ms_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| passed.as_millis())
        .unwrap_or(0)
}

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
