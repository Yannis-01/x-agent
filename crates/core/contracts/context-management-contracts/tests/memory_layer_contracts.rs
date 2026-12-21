//! Contract tests for memory layer types, events and service slots.

use context_management_contracts::memory::{
    AgentMemoryScope, ExperienceCategory, ExperienceIndex, ExperienceIndexEntry, ExperienceNature,
    FeedbackType, LexicalIndex, MigrationReport, SnapshotAction, TierLevel,
};
use cordis_rs::Event;

fn entry() -> ExperienceIndexEntry {
    serde_json::from_value(serde_json::json!({
        "filename": "experience_a.md",
        "title": "Test failure isolation",
        "category": "debugging",
        "nature": "pitfall",
        "tier": "A",
        "qualityScore": 82.5,
        "keywords": ["test", "isolation"],
        "problemPatterns": ["test fails"],
        "updatedAt": "2024-01-01T00:00:00Z",
        "lowQualityRecallCount": 2_u32,
        "positiveFeedback": true
    }))
    .expect("camelCase entry deserializes")
}

#[test]
fn experience_entry_accepts_both_field_formats() {
    let camel = entry();
    assert_eq!(camel.category, ExperienceCategory::Debugging);
    assert_eq!(camel.nature, ExperienceNature::Pitfall);
    assert_eq!(camel.tier, TierLevel::A);
    assert_eq!(camel.quality_score, 82.5_f64);
    assert_eq!(camel.low_quality_recall_count, 2_u32);
    assert!(camel.positive_feedback);
    assert!(camel.updated_at.is_string());

    let snake: ExperienceIndexEntry = serde_json::from_value(serde_json::json!({
        "filename": "experience_b.md",
        "title": "V2 entry",
        "category": "testing",
        "nature": "technique",
        "tier": "S",
        "quality_score": 95.0,
        "keywords": [],
        "problem_patterns": [],
        "updatedAt": 1_700_000_000_000_i64,
        "low_quality_recall_count": 1_u32,
        "positive_feedback": false
    }))
    .expect("snake_case aliases deserialize");
    assert_eq!(snake.category, ExperienceCategory::Testing);
    assert_eq!(snake.nature, ExperienceNature::Technique);
    assert_eq!(snake.tier, TierLevel::S);
    assert_eq!(snake.updated_at, serde_json::json!(1_700_000_000_000_i64));
}

#[test]
fn experience_index_roundtrips_and_tracks_corruption() {
    let index = ExperienceIndex {
        last_updated: "2024-01-01T00:00:00Z".into(),
        last_refined: None,
        active_count: 1_u32,
        archived_count: 0_u32,
        entries: vec![entry()],
        corrupted: true,
    };
    let value = serde_json::to_value(&index).unwrap();
    assert_eq!(value["lastUpdated"], "2024-01-01T00:00:00Z");
    assert!(value.get("corrupted").is_none());
    let parsed: ExperienceIndex = serde_json::from_value(value).unwrap();
    assert_eq!(parsed.entries.len(), 1_usize);
    assert!(!parsed.corrupted);

    let lexical = LexicalIndex {
        last_updated: "2024-01-01T00:00:00Z".into(),
        last_refined: None,
        active_count: 1_u32,
        archived_count: 0_u32,
        entries: vec![entry()],
        df: [("test".to_string(), 1_u32)].into_iter().collect(),
        avg_field_length: [("title".to_string(), 3.0_f64)].into_iter().collect(),
        total_entries: 1_u32,
        corrupted: false,
    };
    let json = serde_json::to_value(&lexical).unwrap();
    assert_eq!(json["totalEntries"], 1_u32);
    assert!(json.get("corrupted").is_none());
}

#[test]
fn memory_layers_enums_and_events_match_design_names() {
    assert_eq!(
        serde_json::to_string(&AgentMemoryScope::User).unwrap(),
        "\"user\""
    );
    assert_eq!(
        serde_json::to_string(&AgentMemoryScope::Project).unwrap(),
        "\"project\""
    );
    assert_eq!(
        serde_json::to_string(&SnapshotAction::PromptUpdate).unwrap(),
        "\"prompt-update\""
    );
    assert_eq!(
        serde_json::to_string(&FeedbackType::Negative).unwrap(),
        "\"negative\""
    );
    assert_eq!(
        context_management_contracts::memory::MemoryExperienceInjectCompletedEvent::NAME,
        "memory-management/memory.experience_inject.completed"
    );
    assert_eq!(
        context_management_contracts::memory::MemoryExperienceFeedbackAppliedEvent::NAME,
        "memory-management/memory.experience_feedback.applied"
    );
    let report = MigrationReport::default();
    assert_eq!(report.migrated_count, 0_u32);
}

#[test]
fn memory_layers_service_slots_use_stable_names() {
    use context_management_contracts::memory::{
        MemoryAgentsService, MemoryExperienceService, MemoryGlobalService, MemoryMigrationService,
        MemoryRulesService,
    };
    use cordis_rs::Service;
    assert_eq!(MemoryGlobalService::NAME, "codeagent.memory.global");
    assert_eq!(MemoryRulesService::NAME, "codeagent.memory.rules");
    assert_eq!(MemoryAgentsService::NAME, "codeagent.memory.agents");
    assert_eq!(MemoryExperienceService::NAME, "codeagent.memory.experience");
    assert_eq!(MemoryMigrationService::NAME, "codeagent.memory.migration");
}

/// SDV for memory layer events: six events keep the unified envelope shape.
#[test]
fn memory_layers_memory_events_use_envelopes() {
    use context_management_contracts::memory::{
        MemoryDeleteEvent, MemoryDeletePayload, MemoryExperienceFeedbackAppliedEvent,
        MemoryExperienceFeedbackAppliedPayload, MemoryExperienceInjectCompletedEvent,
        MemoryExperienceInjectCompletedPayload, MemoryFirstRecallEvent, MemoryFirstRecallPayload,
        MemoryRecallEvent, MemoryRecallPayload, MemoryWriteEvent, MemoryWritePayload,
    };
    fn assert_envelope<E, P>()
    where
        E: Event<Args = context_management_contracts::EventEnvelope<P>, Output = ()>,
    {
    }
    assert_envelope::<MemoryWriteEvent, MemoryWritePayload>();
    assert_envelope::<MemoryDeleteEvent, MemoryDeletePayload>();
    assert_envelope::<MemoryRecallEvent, MemoryRecallPayload>();
    assert_envelope::<MemoryFirstRecallEvent, MemoryFirstRecallPayload>();
    assert_envelope::<MemoryExperienceInjectCompletedEvent, MemoryExperienceInjectCompletedPayload>(
    );
    assert_envelope::<MemoryExperienceFeedbackAppliedEvent, MemoryExperienceFeedbackAppliedPayload>(
    );
    let payload = MemoryExperienceInjectCompletedPayload {
        injected_count: 1_usize,
        text_length: 10_usize,
    };
    let envelope = context_management_contracts::EventEnvelope::new(
        "event-id",
        <MemoryExperienceInjectCompletedEvent as Event>::NAME,
        "2026-01-01T00:00:00.000Z",
        payload.clone(),
    )
    .with_source("memory-management");
    assert_eq!(
        envelope.r#type,
        "memory-management/memory.experience_inject.completed"
    );
    assert_eq!(envelope.source.as_deref(), Some("memory-management"));
    assert_eq!(envelope.properties, payload);
}
