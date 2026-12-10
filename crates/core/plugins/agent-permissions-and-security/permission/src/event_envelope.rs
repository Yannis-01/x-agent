//! 为权限事件生成外层所需的标识和时间。
//!
//! 标识按时间有序，写成 UUIDv7 的布局：前 48 位是 Unix 纪元起的毫秒数，随后是版本号 7、12 位进程号、
//! 变体标记 10，其余是进程内递增的序号，不使用随机数。时间是 RFC 3339 格式的 UTC 时间，精确到毫秒。
//! 可见性和来源由事件类型决定，这里不参与。

use permission_contracts::events::{EventEnvelope, PublicEvent};
use std::sync::atomic::{AtomicU64, Ordering};

/// 为一条权限事件属性生成带统一外层的事件，标识和时间取当前时刻。会话和目录至少提供一个。
pub fn envelope<E: PublicEvent>(
    session_id: Option<&str>,
    workspace: Option<&str>,
    properties: E::Properties,
) -> EventEnvelope<E::Properties> {
    E::envelope(
        now_event_id(),
        now_rfc3339(),
        session_id,
        workspace,
        properties,
    )
}

/// 进程内递增的事件序号；同一毫秒内先后生成的标识靠它区分。
static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 生成一个按时间有序的事件标识，写成 UUID 的 36 位字符串格式。
///
/// 标识只能保证在同一进程里不重复。
fn now_event_id() -> String {
    let ms = unix_ms_now();
    let pid = u64::from(std::process::id() & 0x0FFF);
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1u64 << 62) - 1);
    let high = (u64::try_from(ms).unwrap_or(u64::MAX) << 16) | (0x7 << 12) | pid;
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

/// 当前时间，RFC 3339 格式的 UTC 时间，精确到毫秒。
fn now_rfc3339() -> String {
    format_rfc3339_ms(unix_ms_now())
}

fn unix_ms_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| passed.as_millis())
        .unwrap_or(0)
}

/// 把 Unix 纪元起的毫秒数格式化为 RFC 3339 的 UTC 时间，精确到毫秒。
fn format_rfc3339_ms(unix_ms: u128) -> String {
    const DAY_MS: u128 = 86_400_000;
    let days = unix_ms / DAY_MS;
    let day_ms = unix_ms % DAY_MS;
    // 公历日期的换算：以 400 年为一个纪元，起点取 0000-03-01，使闰日落在纪元的末尾。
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
