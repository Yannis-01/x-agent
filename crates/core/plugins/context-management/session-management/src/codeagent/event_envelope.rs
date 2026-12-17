//! 为 session-management 发布的通知事件生成统一外层：UUIDv7 布局标识、RFC 3339 毫秒时间、
//! source 固定 session-management、会话写入外层 `session_id`。
//!
//! 业务属性不再带 `session_id`，由这里统一补到外层；waterfall 事件不使用外层，不经过这里。

use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::Event;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// 发布事件的插件，写在外层的来源上。
pub(crate) const SOURCE: &str = "session-management";

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// 进程内唯一种子：插件层禁用 std::process，用启动时刻纳秒低 12 位代替 pid 参与 UUID 布局。
static PROCESS_SEED: OnceLock<u64> = OnceLock::new();

/// 为通知事件 `E` 组装外层：事件名取 `E::NAME`，业务属性放在 `properties`，会话写在外层。
///
/// `E::Args` 必须恰好是 `EventEnvelope<P>`，这样 `emit::<E>` 的实参类型由编译器核对，
/// 不会给 waterfall 事件误包外层。
pub fn envelope_for<E, P>(session_id: &SessionId, properties: P) -> E::Args
where
    E: Event<Args = EventEnvelope<P>, Output = ()>,
{
    EventEnvelope::new(now_event_id(), E::NAME, now_rfc3339(), properties)
        .with_source(SOURCE)
        .with_session_id(session_id.as_str())
}

/// 为对外通知事件 `E` 组装外层：与 [`envelope_for`] 同一形状，可见性为对外。
///
/// 只给经注册器登记公开发送的事件用：信封可见性不是 `Public` 时注册器映射会静默跳过，
/// 事件不出进程。需要随信封带出会话事实（目录、父会话等）时，在调用点用 `with_tags`
/// 附加 [`context_management_contracts::session_facts_tags`] 标签。
pub fn public_envelope_for<E, P>(session_id: &SessionId, properties: P) -> E::Args
where
    E: Event<Args = EventEnvelope<P>, Output = ()>,
{
    envelope_for::<E, P>(session_id, properties)
        .with_visibility(context_management_contracts::EventVisibility::Public)
}

/// 订阅方解包：从统一外层取出会话标识与业务属性，二者都取得所有权，便于搬进异步块。
pub fn unpack<P>(envelope: EventEnvelope<P>) -> (SessionId, P) {
    (envelope.session_id(), envelope.properties)
}

fn now_event_id() -> String {
    let ms = unix_ms_now();
    let seed = *PROCESS_SEED.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|passed| u64::from(passed.subsec_nanos()) & 0x0FFF)
            .unwrap_or(0)
    });
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1_u64 << 62) - 1);
    let high = (u64::try_from(ms).unwrap_or(u64::MAX) << 16) | (0x7_u64 << 12) | seed;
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

fn now_rfc3339() -> String {
    format_rfc3339_ms(unix_ms_now())
}

#[cfg(test)]
#[path = "../../tests/unit/codeagent/event_envelope/tests.rs"]
mod tests;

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
