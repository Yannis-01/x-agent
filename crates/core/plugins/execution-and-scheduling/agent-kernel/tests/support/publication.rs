//! Publication sink helpers: a real EventJournal behind the production sink,
//! deterministic clocks and DurableEvent builders for the sdv publication suites.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_event_journal::{EventJournal, EventView, JournalOptions};
use agent_runtime_contracts::agent_kernel::{DurableEvent, PublicFactProjection};
use codeagent_plugin_agent_kernel::digest::domain_digest;
use codeagent_plugin_agent_kernel::{
    FactProjector, PROJECTION_VERSION, PUBLIC_EVENT_DOMAIN, SseEventSink,
};
use super::journal_publication_bus::JournalPublicationBus;
use core_contracts::TurnId;
use core_contracts::agent_kernel::{CommitSeq, Digest, FactId, RunId};

/// Current UTC nanoseconds (saturating).
pub fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A real clock reading the current time.
pub fn real_clock() -> Arc<dyn Fn() -> i64 + Send + Sync> {
    Arc::new(now_nanos)
}

/// A fixed clock returning the same instant on every read.
pub fn fixed_clock(nanos: i64) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    Arc::new(move || nanos)
}

/// One temporary journal with the default dedup window.
pub fn temp_journal() -> Arc<EventJournal> {
    Arc::new(EventJournal::temporary().expect("temporary journal"))
}

/// One journal opened at a directory with an explicit retention window.
pub fn journal_with_retention(
    dir: &std::path::Path,
    retention: std::time::Duration,
) -> Arc<EventJournal> {
    let mut options = JournalOptions::new(dir.to_path_buf());
    options.retention = retention;
    Arc::new(EventJournal::open(options).expect("journal open"))
}

/// The production sink over a journal-backed publication bus.
pub fn sink(journal: Arc<EventJournal>, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> SseEventSink {
    SseEventSink::with_clock(
        Arc::new(JournalPublicationBus::new(journal)),
        Arc::new(FactProjector::new()),
        Some("ws-1".to_string()),
        clock,
    )
}

/// A public projection with the fixed projection version.
pub fn projection(event_type: &str, fact_id: &str, seq: u64) -> PublicFactProjection {
    PublicFactProjection {
        schema_version: 1,
        projection_version: PROJECTION_VERSION.to_string(),
        event_type: event_type.to_string(),
        object_key: "turn:turn-1".to_string(),
        object_revision: None,
        source_turn_id: TurnId::new("turn-1"),
        source_run_id: RunId::new("run-1"),
        source_fact_id: FactId::new(fact_id),
        source_commit_seq: CommitSeq(seq),
        wire_payload: serde_json::json!({ "reason": "completed", "turnID": "turn-1" }),
    }
}

/// A durable event whose payload_digest is the canonical public-event digest.
pub fn durable_event(event_type: &str, fact_id: &str, seq: u64) -> DurableEvent {
    let payload = projection(event_type, fact_id, seq);
    let payload_digest = public_digest(&payload);
    DurableEvent {
        fact_id: FactId::new(fact_id),
        publish_key: format!("agent_kernel:turn-1:{fact_id}"),
        commit_seq: CommitSeq(seq),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::new("turn-1"),
        schema_version: 1,
        payload,
        payload_digest,
    }
}

/// The agent_kernel.public_event.v1 digest of a full public projection.
pub fn public_digest(payload: &PublicFactProjection) -> Digest {
    let value = serde_json::to_value(payload).expect("projection serializes");
    domain_digest(PUBLIC_EVENT_DOMAIN, payload.schema_version, &value).expect("public digest")
}

/// The global view used by the sink cursor.
pub fn global_view() -> EventView {
    EventView::global(Some("ws-1".to_string()))
}

/// A clock backed by a shared atomic cell the test can switch between instants.
pub fn atomic_clock(
    initial: i64,
) -> (
    Arc<dyn Fn() -> i64 + Send + Sync>,
    Arc<std::sync::atomic::AtomicI64>,
) {
    use std::sync::atomic::{AtomicI64, Ordering};
    let cell = Arc::new(AtomicI64::new(initial));
    let reader = Arc::clone(&cell);
    (Arc::new(move || reader.load(Ordering::SeqCst)), cell)
}

/// A publication bus that always fails with Unavailable (journal not saving).
pub struct FailingBus {
    journal: Arc<EventJournal>,
}

impl FailingBus {
    /// Wrap a journal but never confirm a save.
    pub fn new(journal: Arc<EventJournal>) -> Self {
        Self { journal }
    }
}

impl codeagent_plugin_agent_kernel::PublicationBus for FailingBus {
    fn journal(&self) -> Arc<EventJournal> {
        Arc::clone(&self.journal)
    }
    fn publish<'a>(
        &'a self,
        _workspace: Option<String>,
        _key: String,
        _issued_at: i64,
        _input: core_contracts::sse_event::EventAppendInput,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        core_contracts::sse_event::EventAppendReceipt,
                        codeagent_plugin_agent_kernel::PublicationFailure,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(std::future::ready(Err(
            codeagent_plugin_agent_kernel::PublicationFailure::Unavailable,
        )))
    }
}
