//! The id and the timestamp of a `question.*` envelope.
//!
//! The id is time-ordered and laid out like `UUIDv7`. It uses no randomness, so
//! it is only unique within one machine. Plugins in the tools-and-extensions
//! domain must not call process APIs, so the segment that tells processes
//! apart does not use the process id: it uses the moment this process first
//! generated an id.

use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static FIRST_MICROS: OnceLock<u128> = OnceLock::new();

/// Generates a time-ordered id in the 36-character UUID string format.
///
/// The first 48 bits are the milliseconds since the Unix epoch, followed by the
/// version 7 nibble, a 12-bit process segment and the variant bits 10. The
/// remaining 62 bits are a counter that increases within this process.
pub(super) fn now_event_id() -> String {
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
pub(super) fn now_rfc3339() -> String {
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
#[path = "../../tests/unit/plugin/event_envelope.rs"]
mod tests;
