//! 宿主进程级公开事件的统一信封发射口。
//!
//! reload/dispose、模型目录刷新等进程级事实原先经总线 `append` 直写口落账；
//! 现在构造统一信封（uuid v7 布局、RFC3339 毫秒）后经 `EventScopesService`
//! 的 process binding 发布。桥接监听把带发布方信封的进程级记录标成
//! `global_delivery`：全局流一条，每个工作区视图也都能读到（目标 8 的既定
//! 语义）。信封 `type` 沿用对外事件名，读侧直通，无需翻译条目。
//!
//! 同步闭包不能等待发布回执：调用方用 `tokio::spawn` 派发后即返回，保持原
//! 直写口即发即忘的语义；异步场景直接 `await`。

use core_contracts::sse_event::{
    EnvelopeVisibility, EventAppendError, EventAppendInput, PublicEventEnvelope,
};
use core_runtime_services::event_scopes::EventScopesService;
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// 发布失败告警的统一目标与正文前缀，正文固定、类别放属性。
pub(crate) const LOG_TARGET: &str = "codeagent_public_events";

pub(crate) fn error_type(error: EventAppendError) -> &'static str {
    match error {
        EventAppendError::Retired => "retired",
        EventAppendError::SequenceExhausted => "sequence_exhausted",
        EventAppendError::Busy => "busy",
        EventAppendError::Unavailable => "unavailable",
        EventAppendError::RecoveryRequired => "recovery_required",
        EventAppendError::InvalidContext => "invalid_context",
        EventAppendError::PublicationConflict => "publication_conflict",
        EventAppendError::PublicationExpired => "publication_expired",
        EventAppendError::Filtered => "filtered",
    }
}

/// 经 process binding 发布一条进程级公开事件。
///
/// 信封随输入原样落账；发布键是 `{编号}:process`，同一条事实重发只落一次。
pub(crate) async fn publish(
    scopes: &EventScopesService,
    event_type: &str,
    payload: serde_json::Value,
) -> Result<(), EventAppendError> {
    let uuid = now_event_id();
    let envelope = PublicEventEnvelope::new(uuid.as_str(), event_type, now_rfc3339(), payload)
        .with_visibility(EnvelopeVisibility::Public);
    let issued_at = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    scopes
        .0
        .process()
        .publish_input(
            format!("{uuid}:process"),
            issued_at,
            EventAppendInput::from_envelope(envelope),
        )
        .await
        .map(|_| ())
}

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static FIRST_MICROS: OnceLock<u128> = OnceLock::new();

/// Generates a time-ordered id in the 36-character UUID string format.
///
/// The first 48 bits are the milliseconds since the Unix epoch, followed by the
/// version 7 nibble, a 12-bit process segment and the variant bits 10. The
/// remaining 62 bits are a counter that increases within this process. The
/// layout matches `tool-task-list`'s envelope generator; the process segment
/// reuses the first id's microsecond stamp, which is enough to tell two
/// processes on one machine apart without process APIs.
pub(crate) fn now_event_id() -> String {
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

/// The current time as RFC 3339 UTC, to the millisecond.
pub(crate) fn now_rfc3339() -> String {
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

/// Formats milliseconds since the Unix epoch as RFC 3339 UTC, to the millisecond.
fn format_rfc3339_ms(unix_ms: u128) -> String {
    const DAY_MS: u128 = 86_400_000;
    let days = unix_ms / DAY_MS;
    let day_ms = unix_ms % DAY_MS;
    // Civil-from-days with a 400-year era starting on 0000-03-01, which keeps
    // the leap day at the end of the era.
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
#[path = "../../tests/unit/service/process_events.rs"]
mod tests;
