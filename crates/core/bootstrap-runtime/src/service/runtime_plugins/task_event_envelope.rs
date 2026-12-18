//! `task.*` 领域事件的统一外层：标识按时间有序，时间是 RFC 3339 格式。
//!
//! 外层结构、可见性与来源由契约 `task-jobs-contracts` 的事件类型固定；这里只负责
//! 生成标识和时间，并把它们连同发布方给出的会话与业务属性交给 [`TaskEvent::envelope`]。

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use task_jobs_contracts::TaskEvent;

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static FIRST_MICROS: OnceLock<u128> = OnceLock::new();

/// 为一个 `task.*` 业务载荷生成带会话归属的外层。
pub(super) fn envelope<E: TaskEvent>(
    session_id: &str,
    properties: E::Properties,
) -> task_jobs_contracts::EventEnvelope<E::Properties> {
    E::envelope(now_event_id(), now_rfc3339(), session_id, properties)
}

/// 生成一个按时间有序的事件标识，写成 UUID 的 36 位字符串格式。
///
/// 布局与 UUIDv7 一致：前 48 位是 Unix 纪元起的毫秒数，随后是版本号 7、12 位进程
/// 判别位、变体标记 10，其余 62 位是进程内递增的序号。标识不使用随机数。
///
/// 进程判别位取本进程首次生成标识那一刻的微秒数低 12 位，不引用 `std::process`
/// 命名空间（插件边界门禁禁止）。
fn now_event_id() -> String {
    let micros = *FIRST_MICROS.get_or_init(unix_micros_now);
    let process = u64::try_from(micros & 0x0FFF).unwrap_or(u64::MAX);
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1_u64 << 62_u32) - 1_u64);
    let ms = unix_ms_now();
    let high = (u64::try_from(ms).unwrap_or(u64::MAX) << 16_u32) | (0x7_u64 << 12_u32) | process;
    let low = (0b10_u64 << 62_u32) | sequence;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0xFFFF_FFFF_FFFF
    )
}

/// 当前时间，RFC 3339 格式的 UTC，精确到毫秒。
fn now_rfc3339() -> String {
    format_rfc3339_ms(unix_ms_now())
}

fn unix_micros_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|passed| passed.as_micros())
        .unwrap_or(0)
}

fn unix_ms_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|passed| passed.as_millis())
        .unwrap_or(0)
}

/// 把 Unix 纪元起的毫秒数格式化为 RFC 3339 UTC，精确到毫秒。
fn format_rfc3339_ms(unix_ms: u128) -> String {
    const DAY_MS: u128 = 86_400_000;
    let days = unix_ms / DAY_MS;
    let day_ms = unix_ms % DAY_MS;
    // 以 0000-03-01 起算的 400 年纪元做民用历换算，闰日落在纪元末尾。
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

#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_plugins/task_event_envelope.rs"]
mod tests;
