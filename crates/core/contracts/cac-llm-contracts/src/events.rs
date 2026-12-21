//! 模型通知的统一外层和会话绑定。始终以作用域服务持有的绑定为准。

use chrono::{SecondsFormat, Utc};
use cordis_rs::Context;
use cordis_rs::Event;
use core_domain_events::{EventEnvelope, EventVisibility};
use core_runtime_services::event_scopes::{EventScopeBinding, EventScopesService};
use std::sync::atomic::{AtomicU64, Ordering};

static EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Fill the metadata shared by model notifications. The caller supplies the scope.
pub fn envelope<E, P>(source: &'static str, properties: P) -> EventEnvelope<P>
where
    E: Event<Args = EventEnvelope<P>, Output = ()>,
{
    let now = Utc::now();
    let time = now.timestamp_millis().max(0) as u64;
    // Match session-management's UUIDv7 layout without accessing the OS process.
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let seed = SEED.get_or_init(|| u64::from(now.timestamp_subsec_nanos() & 0x0fff));
    let high = (time << 16) | 0x7000 | *seed;
    // Reserve a distinct sequence bit from the agent-runtime generator.
    let sequence = EVENT_SEQUENCE.fetch_add(1, Ordering::Relaxed) & ((1 << 61) - 1);
    let low = (0b101u64 << 61) | sequence;
    let id = format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xffff,
        high & 0xffff,
        low >> 48,
        low & 0xffff_ffff_ffff,
    );
    EventEnvelope::new(
        id,
        E::NAME,
        now.to_rfc3339_opts(SecondsFormat::Millis, true),
        properties,
    )
    .with_source(source)
}

/// Resolve the session once at bind time. Never use a later session with the same ID.
pub fn model_session_binding(context: &Context, id: &str) -> Option<EventScopeBinding> {
    context
        .get::<EventScopesService>()
        .ok()?
        .call(|scopes, _| scopes.0.session(id))
        .ok()?
}

const SESSION_GENERATION: &str = "session_generation";

/// A model call can outlive its session. Carry the generation in internal metadata only.
pub fn tag_model_session<P>(
    mut event: EventEnvelope<P>,
    binding: Option<&EventScopeBinding>,
) -> EventEnvelope<P> {
    if let Some(origin) = binding.map(EventScopeBinding::origin)
        && event.session_id == origin.session
        && let Some(generation) = origin.session_generation
    {
        event
            .meta
            .tags
            .get_or_insert_with(Default::default)
            .insert(SESSION_GENERATION.into(), generation.to_string());
        event.workspace = origin.workspace.clone();
    }
    event
}

/// Resolve the original binding for delayed public projections. The publisher also
/// checks the binding's admission flag when it writes the event to the journal.
pub fn public_model_binding<P>(
    context: &Context,
    event: &EventEnvelope<P>,
) -> Option<EventScopeBinding> {
    if event.visibility != EventVisibility::Public {
        return None;
    }
    let generation = event
        .meta
        .tags
        .as_ref()?
        .get(SESSION_GENERATION)?
        .parse::<u64>()
        .ok()?;
    let binding = model_session_binding(context, event.session_id.as_deref()?)?;
    let origin = binding.origin();
    (origin.session_generation == Some(generation) && origin.workspace == event.workspace)
        .then_some(binding)
}
