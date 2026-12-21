//! Local Cordis dream.* events aligned with core-wire dream properties.

use context_management_contracts::{EventEnvelope, EventVisibility};
use cordis_plugin_sdk::Event;
use core_wire::events::dream::{
    EventDreamAbortedProperties, EventDreamCompletedProperties, EventDreamFailedProperties,
    EventDreamProgressProperties, EventDreamStartedProperties,
};

macro_rules! dream_event {
    ($name:ident, $event:literal, $props:ty) => {
        /// Dream event carried in the unified envelope.
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = EventEnvelope<$props>;
            type Output = ();
        }
    };
}

dream_event!(
    DreamStartedEvent,
    "dream.started",
    EventDreamStartedProperties
);
dream_event!(
    DreamProgressEvent,
    "dream.progress",
    EventDreamProgressProperties
);
dream_event!(
    DreamCompletedEvent,
    "dream.completed",
    EventDreamCompletedProperties
);
dream_event!(DreamFailedEvent, "dream.failed", EventDreamFailedProperties);
dream_event!(
    DreamAbortedEvent,
    "dream.aborted",
    EventDreamAbortedProperties
);

/// Source written into public event envelopes.
pub const EVENT_SOURCE: &str = "memory-dream";

/// Format Unix milliseconds as RFC3339 UTC.
pub fn format_rfc3339_ms(now_ms: i64) -> String {
    let day_ms = 86_400_000_i64;
    let days = now_ms.div_euclid(day_ms);
    let day_ms_in_day = now_ms.rem_euclid(day_ms);
    let z = days + 719_468_i64;
    let era = z.div_euclid(146_097_i64);
    let doe = z - era * 146_097_i64;
    let yoe = (doe - doe / 1_460_i64 + doe / 36_524_i64 - doe / 146_096_i64) / 365_i64;
    let doy = doe - (365_i64 * yoe + yoe / 4_i64 - yoe / 100_i64);
    let mp = (5_i64 * doy + 2_i64) / 153_i64;
    let day = doy - (153_i64 * mp + 2_i64) / 5_i64 + 1_i64;
    let month = if mp < 10_i64 { mp + 3_i64 } else { mp - 9_i64 };
    let year = yoe + era * 400_i64 + i64::from(month <= 2_i64);
    let hour = day_ms_in_day / 3_600_000_i64;
    let minute = day_ms_in_day / 60_000_i64 % 60_i64;
    let second = day_ms_in_day / 1_000_i64 % 60_i64;
    let millis = day_ms_in_day % 1_000_i64;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Build a public dream event envelope.
pub fn public_envelope<P>(
    event_name: &str,
    timestamp: &str,
    session_id: &str,
    properties: P,
) -> EventEnvelope<P> {
    EventEnvelope::new(
        uuid::Uuid::new_v4().to_string(),
        event_name,
        timestamp,
        properties,
    )
    .with_visibility(EventVisibility::Public)
    .with_source(EVENT_SOURCE)
    .with_session_id(session_id)
}
