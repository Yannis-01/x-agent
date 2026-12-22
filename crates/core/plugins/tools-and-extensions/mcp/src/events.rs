//! 为 MCP 客户端的通知事件生成标识和时间，并把事件发到事件总线上。
//!
//! 外层的结构定义在契约里，这里只负责生成标识和时间。标识按时间有序，布局与 `UUIDv7`
//! 一致：不依赖随机数，只保证同一台机器上不重复。工具与扩展域的插件不能调用进程接口，
//! 所以区分进程的那一段不用进程号，改用本进程第一次生成标识的时刻。

use cordis_plugin_sdk::Context;
use mcp_contracts::McpEvent;
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// 进程内递增的事件序号；同一毫秒内先后生成的标识靠它区分。
static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 本进程第一次生成标识的时刻，Unix 纪元起的微秒数。
static FIRST_MICROS: OnceLock<u128> = OnceLock::new();

/// 发布一个 MCP 的通知事件。
///
/// 事件属于 `session_id` 这个会话；没有会话时归属 `workspace` 这个目录。事件无法分发时
/// 只记录日志：通知失败不影响问询本身。
pub(crate) fn publish<E: McpEvent>(
    context: &Context,
    session_id: Option<&str>,
    workspace: Option<&str>,
    properties: E::Properties,
) {
    let envelope = E::envelope(
        now_event_id(),
        now_rfc3339(),
        session_id,
        workspace,
        properties,
    );
    if let Err(error) = context.emit::<E>(envelope) {
        agent_telemetry::event!(Debug, "an MCP notification event cannot be dispatched");
        tracing::debug!(
            %error,
            event = E::NAME,
            "an MCP notification event cannot be dispatched"
        );
    }
}

/// 生成一个按时间有序的事件标识，写成 UUID 的 36 位字符串格式。
///
/// 前 48 位是 Unix 纪元起的毫秒数，随后是版本号 7、12 位的进程区分段、变体标记 10，
/// 其余 62 位是进程内递增的序号。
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

/// 当前时间，RFC 3339 格式的 UTC 时间，精确到毫秒。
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

#[cfg(test)]
#[path = "../tests/unit/events/tests.rs"]
mod tests;
