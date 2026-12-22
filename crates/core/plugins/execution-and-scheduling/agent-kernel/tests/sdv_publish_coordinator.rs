//! SDV: PublishCoordinator over PR-4 SqliteRunStore.scan_publishable (AK-AC-13/14).
//! Contiguous public/processed prefixes, Suppress evidence, window gap + reset
//! gating, journal-receipt-only Published, dedup rescan and ephemeral-drop rebuild.
//!
//! admit commits a RunAdmitted fact at seq1 (Suppress); later batches continue the
//! Turn commit sequence, so the prefixes below count that first suppressed fact.

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use agent_runtime_contracts::agent_kernel::{EventSink, RunStore};
use codeagent_plugin_agent_kernel::{
    FactProjector, PROJECTION_VERSION, PublishCoordinator, PublishStateStore,
    SqlitePublishStateStore, SseEventSink,
};
use core_contracts::agent_kernel::{
    ApprovalResolution, DurableFact, PublicationGapReason, RunTerminal,
};
use core_contracts::{ApprovalId, TurnId};
use support::publication::{FailingBus, atomic_clock, now_nanos, sink as make_sink, temp_journal};
use support::{
    admit, approval_pending, call_prepared, commit_request, new_fact, sqlite_store_at,
    succeeded_outcome, temp_db,
};

fn turn() -> TurnId {
    TurnId::new("turn-1")
}

fn coordinator(
    store: Arc<dyn RunStore>,
    sink: Arc<dyn EventSink>,
    state: Arc<SqlitePublishStateStore>,
) -> PublishCoordinator {
    PublishCoordinator::new(store, sink, state, Arc::new(FactProjector::new()), 16)
}

// covers: AK-F-014
#[tokio::test]
async fn suppress_crosses_processed_prefix_without_journal_write() {
    let db = temp_db();
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let sink = Arc::new(make_sink(Arc::clone(&journal), atomic_clock(now_nanos()).0));
    let state = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-batch",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-prepared", call_prepared("call-1")),
                new_fact(
                    "fact-terminal",
                    DurableFact::RunTerminal {
                        terminal: RunTerminal::Completed,
                    },
                ),
            ],
        ))
        .await
        .unwrap();
    let outcome = coord.publish_turn(&turn()).await.unwrap();
    assert!(outcome.stopped_at_gap.is_none());
    // seq1 RunAdmitted + seq2 CallPrepared are Suppress; seq3 terminal publishes.
    assert_eq!(outcome.state.checkpoint.processed_prefix, 3);
    assert_eq!(outcome.state.checkpoint.public_prefix, 3);
    assert_eq!(outcome.state.suppressed.len(), 2);
    assert!(
        outcome
            .state
            .suppressed
            .iter()
            .any(|item| item.fact_id.as_str() == "fact-prepared")
    );
    assert!(
        outcome
            .state
            .suppressed
            .iter()
            .all(|item| item.projection_version == PROJECTION_VERSION)
    );
    assert!(outcome.state.gaps.is_empty());
    assert_eq!(journal.position(), 1);
}

// covers: AK-F-014, UC-AK-05
#[tokio::test]
async fn window_gap_stops_prefixes_until_reset_then_public_never_crosses() {
    let db = temp_db();
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let (clock, cell) = atomic_clock(now_nanos());
    let sink = Arc::new(make_sink(Arc::clone(&journal), clock));
    let state = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    // seq1 RunAdmitted(Suppress), seq2 asked(Publish), seq3 prepared(Suppress).
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b1",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-asked", approval_pending("call-1", "appr-1")),
                new_fact("fact-prepared", call_prepared("call-1")),
            ],
        ))
        .await
        .unwrap();
    let first = coord.publish_turn(&turn()).await.unwrap();
    assert_eq!(first.state.checkpoint.processed_prefix, 3);
    assert_eq!(first.state.checkpoint.public_prefix, 3);

    // seq4 is a registered projection (a second asked) but the clock is now
    // outside the window. A non-terminal fact keeps the Run open for seq5.
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b2",
            lease.fencing_token.0,
            2,
            vec![new_fact(
                "fact-asked2",
                approval_pending("call-2", "appr-2"),
            )],
        ))
        .await
        .unwrap();
    cell.store(now_nanos() - 25 * 60 * 60 * 1_000_000_000, Ordering::SeqCst);
    let gap = coord.publish_turn(&turn()).await.unwrap();
    assert_eq!(gap.stopped_at_gap, Some(4));
    assert_eq!(gap.state.checkpoint.processed_prefix, 3);
    assert_eq!(gap.state.checkpoint.public_prefix, 3);
    assert_eq!(gap.state.checkpoint.reset_required_through, Some(4));
    assert_eq!(gap.state.gaps.len(), 1);
    assert_eq!(
        gap.state.gaps[0].reason,
        PublicationGapReason::DedupWindowExpired
    );
    let gap_key = gap.state.gaps[0].publish_key.clone();

    // Without reset the processed prefix cannot cross the gap.
    let again = coord.publish_turn(&turn()).await.unwrap();
    assert_eq!(again.state.checkpoint.processed_prefix, 3);
    assert!(!again.state.is_reset_recorded(&gap_key));

    // Reset persists the gap baseline; processed crosses, public stays before it.
    let reset = coord.record_reset(&turn(), &gap_key).unwrap();
    assert!(reset.is_reset_recorded(&gap_key));
    assert_eq!(reset.checkpoint.processed_prefix, 4);
    assert_eq!(reset.checkpoint.public_prefix, 3);

    // seq5 replied publishes after the reset; processed advances, public stays capped.
    cell.store(now_nanos(), Ordering::SeqCst);
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b3",
            lease.fencing_token.0,
            3,
            vec![new_fact(
                "fact-replied",
                DurableFact::ApprovalResolved {
                    approval_id: ApprovalId::new("appr-1"),
                    resolution: ApprovalResolution::Denied,
                },
            )],
        ))
        .await
        .unwrap();
    let after = coord.publish_turn(&turn()).await.unwrap();
    assert!(after.stopped_at_gap.is_none());
    assert_eq!(after.state.checkpoint.processed_prefix, 5);
    assert_eq!(after.state.checkpoint.public_prefix, 3);
    // The gap fact never reached the journal; asked + replied did.
    assert_eq!(journal.position(), 2);
}

// covers: AK-F-014
#[tokio::test]
async fn failed_save_never_advances_the_public_prefix() {
    let db = temp_db();
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let sink = Arc::new(SseEventSink::new(
        Arc::new(FailingBus::new(Arc::clone(&journal))),
        Arc::new(FactProjector::new()),
        Some("ws-1".to_string()),
    ));
    let state = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b1",
            lease.fencing_token.0,
            1,
            vec![new_fact(
                "fact-terminal",
                DurableFact::RunTerminal {
                    terminal: RunTerminal::Completed,
                },
            )],
        ))
        .await
        .unwrap();
    let outcome = coord.publish_turn(&turn()).await.unwrap();
    // seq1 RunAdmitted suppressed; seq2 terminal fails to save -> gap at 2.
    assert_eq!(outcome.stopped_at_gap, Some(2));
    assert_eq!(outcome.state.checkpoint.public_prefix, 1);
    assert_eq!(outcome.state.checkpoint.processed_prefix, 1);
    assert_eq!(
        outcome.state.gaps[0].reason,
        PublicationGapReason::PublicationRejected
    );
    assert_eq!(journal.position(), 0);
}

// covers: AK-F-014
#[tokio::test]
async fn lost_checkpoint_rescan_dedups_within_window() {
    let db = temp_db();
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let sink = Arc::new(make_sink(Arc::clone(&journal), atomic_clock(now_nanos()).0));
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b1",
            lease.fencing_token.0,
            1,
            vec![new_fact(
                "fact-terminal",
                DurableFact::RunTerminal {
                    terminal: RunTerminal::Completed,
                },
            )],
        ))
        .await
        .unwrap();
    let state = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    coord.publish_turn(&turn()).await.unwrap();
    let position = journal.position();
    assert_eq!(position, 1);

    // A fresh state store (checkpoint lost) rescans from 0 and relies on dedup.
    let fresh = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord2 = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        fresh,
    );
    let outcome = coord2.publish_turn(&turn()).await.unwrap();
    assert_eq!(outcome.state.checkpoint.processed_prefix, 2);
    assert_eq!(journal.position(), position);
}

// covers: AK-F-005, UC-AK-05
#[tokio::test]
async fn dropped_ephemeral_deltas_rebuild_the_view_from_durable_facts() {
    let db = temp_db();
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let sink = Arc::new(make_sink(Arc::clone(&journal), atomic_clock(now_nanos()).0));
    let state = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b1",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-prepared", call_prepared("call-1")),
                new_fact("fact-outcome", succeeded_outcome("call-1", None)),
                new_fact(
                    "fact-terminal",
                    DurableFact::RunTerminal {
                        terminal: RunTerminal::Completed,
                    },
                ),
            ],
        ))
        .await
        .unwrap();
    coord.publish_turn(&turn()).await.unwrap();

    // Online preview deltas exist only in the transient channel.
    let mut preview = sink.subscribe_preview().unwrap();
    let delta = agent_runtime_contracts::agent_kernel::EphemeralDelta {
        run_id: core_contracts::agent_kernel::RunId::new("run-1"),
        attempt_id: core_contracts::agent_kernel::AttemptId::new("attempt-1"),
        segment_id: core_contracts::agent_kernel::SegmentId::new("seg-1"),
        segment_seq: 1,
        kind: agent_runtime_contracts::agent_kernel::DeltaKind::Text,
        payload: agent_runtime_contracts::agent_kernel::PublicDeltaProjection {
            content: serde_json::json!({ "text": "partial" }),
        },
    };
    sink.ephemeral(delta).await.unwrap();
    assert!(preview.try_recv().is_ok());

    let before = coord.rebuild_view(&turn()).await.unwrap();
    let journal_position = journal.position();
    // Drop all transient previews; durable facts and journal are untouched.
    sink.clear_preview().unwrap();
    let after = coord.rebuild_view(&turn()).await.unwrap();
    assert_eq!(before, after);
    assert_eq!(after.terminal, Some(RunTerminal::Completed));
    assert_eq!(
        after.tool_outcomes,
        vec![("call-1".to_string(), "completed".to_string())]
    );
    assert_eq!(after.source_commit_seq, 4);
    assert_eq!(journal.position(), journal_position);
}

// covers: AK-F-014, UC-AK-02
#[tokio::test]
async fn resolved_approval_rebuild_has_no_ghost_pending() {
    let db = temp_db();
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let sink = Arc::new(make_sink(Arc::clone(&journal), atomic_clock(now_nanos()).0));
    let state = Arc::new(SqlitePublishStateStore::open_in_memory().unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b1",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-asked", approval_pending("call-1", "appr-1")),
                new_fact(
                    "fact-replied",
                    DurableFact::ApprovalResolved {
                        approval_id: ApprovalId::new("appr-1"),
                        resolution: ApprovalResolution::Approved(Box::new(support::grant(
                            "turn-1", "run-1", "call-1", "grant-1",
                        ))),
                    },
                ),
            ],
        ))
        .await
        .unwrap();
    coord.publish_turn(&turn()).await.unwrap();
    let view = coord.rebuild_view(&turn()).await.unwrap();
    // The historical asked projection only triggers a query; the resolved fact
    // shows the approval is answered, so no ghost pending popup remains.
    assert_eq!(
        view.resolved_approvals,
        vec![("appr-1".to_string(), "once".to_string())]
    );
}

// covers: AK-F-014
#[tokio::test]
async fn checkpoint_gap_and_reset_persist_across_reopen() {
    let db = temp_db();
    let state_path = db.path().with_file_name("publish-state.sqlite");
    let store = Arc::new(sqlite_store_at(db.path()));
    let journal = temp_journal();
    let (clock, cell) = atomic_clock(now_nanos());
    let sink = Arc::new(make_sink(Arc::clone(&journal), clock));
    let lease = admit(store.as_ref(), "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b1",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-asked", approval_pending("call-1", "appr-1")),
                new_fact("fact-prepared", call_prepared("call-1")),
            ],
        ))
        .await
        .unwrap();
    let state = Arc::new(SqlitePublishStateStore::open(&state_path).unwrap());
    let coord = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&state),
    );
    coord.publish_turn(&turn()).await.unwrap();
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-b2",
            lease.fencing_token.0,
            2,
            vec![new_fact(
                "fact-asked2",
                approval_pending("call-2", "appr-2"),
            )],
        ))
        .await
        .unwrap();
    cell.store(now_nanos() - 25 * 60 * 60 * 1_000_000_000, Ordering::SeqCst);
    let gap = coord.publish_turn(&turn()).await.unwrap();
    assert_eq!(gap.stopped_at_gap, Some(4));
    let gap_key = gap.state.gaps[0].publish_key.clone();
    drop(coord);
    drop(state);

    // Reopen the durable publish state: checkpoint, gap and reset baseline survive.
    let reopened = Arc::new(SqlitePublishStateStore::open(&state_path).unwrap());
    let loaded = reopened.load(&turn()).unwrap();
    assert_eq!(loaded.checkpoint.processed_prefix, 3);
    assert_eq!(loaded.checkpoint.public_prefix, 3);
    assert_eq!(loaded.checkpoint.reset_required_through, Some(4));
    assert_eq!(loaded.gaps.len(), 1);
    assert!(!loaded.is_reset_recorded(&gap_key));

    let coord2 = coordinator(
        Arc::clone(&store) as Arc<dyn RunStore>,
        Arc::clone(&sink) as Arc<dyn EventSink>,
        Arc::clone(&reopened),
    );
    let reset = coord2.record_reset(&turn(), &gap_key).unwrap();
    assert_eq!(reset.checkpoint.processed_prefix, 4);
    assert_eq!(reset.checkpoint.public_prefix, 3);
    drop(coord2);
    drop(reopened);

    // The reset record itself is durable: public prefix still never crosses.
    let again = SqlitePublishStateStore::open(&state_path).unwrap();
    let persisted = again.load(&turn()).unwrap();
    assert!(persisted.is_reset_recorded(&gap_key));
    assert_eq!(persisted.checkpoint.processed_prefix, 4);
    assert_eq!(persisted.checkpoint.public_prefix, 3);
}
