//! SDV for the shared memory notification event envelope helper.
use codeagent_plugin_memory_management::event_envelope::{SOURCE, envelope_for};
use context_management_contracts::EventEnvelope;
use context_management_contracts::EventVisibility;
use context_management_contracts::memory::{
    MemoryDeleteEvent, MemoryDeletePayload, MemoryExperienceFeedbackAppliedEvent,
    MemoryExperienceFeedbackAppliedPayload, MemoryExperienceInjectCompletedEvent,
    MemoryExperienceInjectCompletedPayload, MemoryFirstRecallEvent, MemoryFirstRecallPayload,
    MemoryRecallEvent, MemoryRecallPayload, MemoryWriteEvent, MemoryWritePayload,
};
use cordis_rs::Event;

#[test]
fn memory_event_envelopes_have_uniform_fields() {
    macro_rules! check {
        ($event:ty, $payload:expr, $name:literal) => {{
            let payload = $payload;
            let envelope = envelope_for::<$event, _>(payload.clone());
            assert_eq!(<$event as Event>::NAME, $name);
            assert_eq!(envelope.r#type, $name);
            assert_eq!(envelope.source.as_deref(), Some(SOURCE));
            assert_eq!(envelope.source.as_deref(), Some("memory-management"));
            assert_eq!(envelope.properties, payload);
            assert_eq!(envelope.visibility, EventVisibility::Internal);
            assert!(envelope.session_id.is_none());
            let _: EventEnvelope<_> = envelope;
        }};
    }
    check!(
        MemoryWriteEvent,
        MemoryWritePayload {
            memory_dir: "/mem".into(),
            filename: "a.md".into(),
            memory_type: "user".into()
        },
        "memory-management/memory.write"
    );
    check!(
        MemoryDeleteEvent,
        MemoryDeletePayload {
            memory_dir: "/mem".into(),
            filename: "a.md".into(),
            reason: "expired".into()
        },
        "memory-management/memory.delete"
    );
    check!(
        MemoryRecallEvent,
        MemoryRecallPayload {
            memory_dir: "/mem".into(),
            filename: "a.md".into(),
            source: "workspace".into()
        },
        "memory-management/memory.recall"
    );
    check!(
        MemoryFirstRecallEvent,
        MemoryFirstRecallPayload {
            memory_dir: "/mem".into()
        },
        "memory-management/memory.search.first_recall"
    );
    check!(
        MemoryExperienceInjectCompletedEvent,
        MemoryExperienceInjectCompletedPayload {
            injected_count: 1_usize,
            text_length: 10_usize
        },
        "memory-management/memory.experience_inject.completed"
    );
    check!(
        MemoryExperienceFeedbackAppliedEvent,
        MemoryExperienceFeedbackAppliedPayload {
            feedback_type: "positive".into(),
            target_files: 1_usize
        },
        "memory-management/memory.experience_feedback.applied"
    );
    let envelope = envelope_for::<MemoryWriteEvent, _>(MemoryWritePayload {
        memory_dir: "/mem".into(),
        filename: "a.md".into(),
        memory_type: "user".into(),
    });
    assert_eq!(envelope.uuid.len(), 36_usize);
    assert_eq!(envelope.uuid.matches('-').count(), 4_usize);
    assert!(envelope.timestamp.ends_with('Z'));
    assert!(envelope.timestamp.contains('T'));
    assert!(envelope.timestamp.contains('.'));
    assert_eq!(envelope.version, "v1");
}
