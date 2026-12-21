//! SDV for memory domain contracts: serde shapes, event names and fail-soft types.
use std::collections::{HashMap, HashSet};

use context_management_contracts::memory::{
    DegradeReason, FindRelevantMemoriesOptions, Fts5Match, MemoryDeleteEvent, MemoryDeletePayload,
    MemoryError, MemoryFirstRecallEvent, MemoryFirstRecallPayload, MemoryFrontmatterType,
    MemoryHeader, MemoryIndex, MemoryIndexEntry, MemoryIndexService, MemoryLayer,
    MemoryRecallEvent, MemoryRecallPayload, MemoryStatEntry, MemoryStatsService, MemoryType,
    MemoryWorkspaceService, MemoryWriteEvent, MemoryWritePayload, RelevantMemory,
};
use cordis_rs::Event;
use core_contracts::CancellationToken;
use std::sync::Arc;

/// SDV for memory event names and payload field names.
/// # Brief
/// Assert the four event names and serialized payload shapes from design 3.1.6.9.
#[test]
fn sdv_memory_event_names_and_payload_shapes() {
    assert_eq!(
        <MemoryWriteEvent as Event>::NAME,
        "memory-management/memory.write"
    );
    assert_eq!(
        <MemoryDeleteEvent as Event>::NAME,
        "memory-management/memory.delete"
    );
    assert_eq!(
        <MemoryRecallEvent as Event>::NAME,
        "memory-management/memory.recall"
    );
    assert_eq!(
        <MemoryFirstRecallEvent as Event>::NAME,
        "memory-management/memory.search.first_recall"
    );

    let write = MemoryWritePayload {
        memory_dir: "/mem".into(),
        filename: "a.md".into(),
        memory_type: "user".into(),
    };
    assert_eq!(
        serde_json::to_value(&write).unwrap(),
        serde_json::json!({"memory_dir": "/mem", "filename": "a.md", "memory_type": "user"})
    );
    let delete = MemoryDeletePayload {
        memory_dir: "/mem".into(),
        filename: "a.md".into(),
        reason: "expired".into(),
    };
    assert_eq!(
        serde_json::to_value(&delete).unwrap(),
        serde_json::json!({"memory_dir": "/mem", "filename": "a.md", "reason": "expired"})
    );
    let recall = MemoryRecallPayload {
        memory_dir: "/mem".into(),
        filename: "a.md".into(),
        source: "workspace".into(),
    };
    assert_eq!(
        serde_json::to_value(&recall).unwrap(),
        serde_json::json!({"memory_dir": "/mem", "filename": "a.md", "source": "workspace"})
    );
    let first = MemoryFirstRecallPayload {
        memory_dir: "/mem".into(),
    };
    assert_eq!(
        serde_json::to_value(&first).unwrap(),
        serde_json::json!({"memory_dir": "/mem"})
    );
    assert_eq!(
        <MemoryIndexService as cordis_rs::Service>::NAME,
        "codeagent.memory.index"
    );
    assert_eq!(
        <MemoryStatsService as cordis_rs::Service>::NAME,
        "codeagent.memory.stats"
    );
    assert_eq!(
        <MemoryWorkspaceService as cordis_rs::Service>::NAME,
        "codeagent.memory.workspace"
    );
}

/// SDV for memory domain data-model serde names.
/// # Brief
/// Verify PascalCase MemoryType, snake_case frontmatter/layer, stats field names and aliases.
#[test]
fn sdv_memory_types_and_stats_serde_shape() {
    assert_eq!(
        serde_json::to_value(MemoryType::AutoMem).unwrap(),
        "AutoMem"
    );
    assert_eq!(
        serde_json::to_value(MemoryFrontmatterType::Experience).unwrap(),
        "experience"
    );
    assert_eq!(
        serde_json::to_value(MemoryLayer::Persistent).unwrap(),
        "persistent"
    );

    let entry = MemoryStatEntry {
        recall_count: 2,
        last_accessed_at_ms: 1000,
        low_quality_recall_count: 1,
        last_negative_feedback_at_ms: 2000,
        last_positive_feedback_at_ms: 3000,
        low_quality_hit_count: 4,
    };
    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "recall_count": 2,
            "last_accessed_at_ms": 1000,
            "low_quality_recall_count": 1,
            "last_negative_feedback_at_ms": 2000,
            "last_positive_feedback_at_ms": 3000,
            "lowQualityHitCount": 4
        })
    );
    let camel: MemoryStatEntry = serde_json::from_value(serde_json::json!({
        "recallCount": 3,
        "lastAccessedAtMs": 10,
        "lowQualityRecallCount": 2,
        "lastNegativeFeedbackAtMs": 20,
        "lastPositiveFeedbackAtMs": 30,
        "lowQualityHitCount": 5
    }))
    .unwrap();
    assert_eq!(camel.recall_count, 3);
    assert_eq!(camel.last_accessed_at_ms, 10);
    assert_eq!(camel.low_quality_recall_count, 2);
    assert_eq!(camel.low_quality_hit_count, 5);

    let description = serde_json::to_value(RelevantMemory {
        path: "/mem/a.md".into(),
        mtime_ms: 42,
        description: "desc".into(),
        score_ratio: 1.0,
    })
    .unwrap();
    assert_eq!(
        description,
        serde_json::json!({
            "path": "/mem/a.md",
            "mtime_ms": 42,
            "description": "desc",
            "score_ratio": 1.0
        })
    );
    let entry = MemoryIndexEntry {
        filename: "a.md".into(),
        description: "desc".into(),
        content: "content".into(),
        r#type: "user".into(),
        layer: Some("dynamic".into()),
    };
    assert_eq!(serde_json::to_value(entry).unwrap()["type"], "user");
    let hit = Fts5Match {
        filename: "a.md".into(),
        filepath: "/mem/a.md".into(),
        description: "desc".into(),
        r#type: "user".into(),
        score: 2.0,
        normalized_score: 0.5,
    };
    assert_eq!(serde_json::to_value(hit).unwrap()["normalized_score"], 0.5);
}

/// SDV for fail-soft error and option defaults.
/// # Brief
/// Verify error display/serialization, option defaults and header shape.
#[test]
fn sdv_memory_error_and_options_are_fail_soft() {
    let error = MemoryError::IndexUnavailable;
    assert_eq!(error.to_string(), "memory index unavailable");
    let error = MemoryError::PathForbidden("outside".into());
    assert_eq!(error.to_string(), "path forbidden: outside");
    let io_error = MemoryError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
    assert!(io_error.to_string().contains("missing"));
    let encoded = serde_json::to_value(&io_error).unwrap();
    assert_eq!(encoded["kind"], "io");

    let opts = FindRelevantMemoriesOptions::default();
    assert!(opts.cancel_signal.is_none());
    assert!(opts.already_surfaced.is_empty());
    assert!(opts.query_chain_id.is_none());
    assert!(opts.exclude_types.is_empty());
    let opts = FindRelevantMemoriesOptions {
        cancel_signal: Some(CancellationToken::new()),
        already_surfaced: HashSet::from(["/mem/a.md".into()]),
        query_chain_id: Some("chain".into()),
        exclude_types: HashSet::from(["persistent".into()]),
    };
    assert_eq!(opts.already_surfaced.len(), 1);

    let _ = MemoryHeader {
        filename: "a.md".into(),
        mtime_ms: 1,
        description: "d".into(),
        r#type: Some(MemoryFrontmatterType::User),
        recall_count: 0,
        last_accessed_at_ms: 0,
    };
    let stats: HashMap<String, MemoryStatEntry> = HashMap::new();
    assert!(stats.is_empty());
    let _ = DegradeReason::NegativeFeedback;
}

struct FakeIndex;
impl MemoryIndex for FakeIndex {
    fn find_relevant(
        &self,
        _query: &str,
        _memory_dir: &str,
        _opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        Ok(vec![RelevantMemory {
            path: "/mem/a.md".into(),
            mtime_ms: 1,
            description: "fake".into(),
            score_ratio: 1.0,
        }])
    }
}

/// SDV for token type alias usability.
/// # Brief
/// Ensure the trait object can be stored in Arc and invoked.
#[test]
fn sdv_memory_index_trait_object_is_usable() {
    let index: Arc<dyn MemoryIndex> = Arc::new(FakeIndex);
    let hits = index
        .find_relevant("q", "/mem", &FindRelevantMemoriesOptions::default())
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].description, "fake");
}

/// SDV for memory event envelopes: Args is EventEnvelope and envelope fields carry type/source/properties.
#[test]
fn sdv_memory_events_use_envelopes() {
    fn assert_envelope<E, P>()
    where
        E: Event<Args = context_management_contracts::EventEnvelope<P>, Output = ()>,
    {
    }
    assert_envelope::<MemoryWriteEvent, MemoryWritePayload>();
    assert_envelope::<MemoryDeleteEvent, MemoryDeletePayload>();
    assert_envelope::<MemoryRecallEvent, MemoryRecallPayload>();
    assert_envelope::<MemoryFirstRecallEvent, MemoryFirstRecallPayload>();
    let write = MemoryWritePayload {
        memory_dir: "/mem".into(),
        filename: "a.md".into(),
        memory_type: "user".into(),
    };
    let envelope = context_management_contracts::EventEnvelope::new(
        "event-id",
        <MemoryWriteEvent as Event>::NAME,
        "2026-01-01T00:00:00.000Z",
        write.clone(),
    )
    .with_source("memory-management");
    assert_eq!(envelope.r#type, "memory-management/memory.write");
    assert_eq!(envelope.source.as_deref(), Some("memory-management"));
    assert_eq!(envelope.properties, write);
}
