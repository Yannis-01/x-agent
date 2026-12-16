//! SDV: the durable SQLite RunStore survives reopens and arbitrates competing
//! writers across connections and processes (storage_and_policy.md 3.1/3.10,
//! commit_and_recovery.md 3.2/3.4/3.7). Every case asserts the same predicates
//! the in-memory reference enforces, plus durable recovery of fences,
//! revisions, receipts and mint counters.

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::agent_kernel::{HistoryQuery, LoadRun, PublishScan, RecoveryScan};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{
    CommitSeq, DurableFact, FactKind, KernelErrorCode, OutcomeResolved, ResolvedToolOutcome,
    RunTerminal, ToolOutcome, ToolResultData,
};
use support::*;

/// Admits one Run and commits a prepared call plus its reply.
async fn admitted_with_reply(store: &SqliteRunStore) -> u64 {
    let lease = admit(store, "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-reply",
            lease.fencing_token.0,
            lease.handle.accepted_revision,
            vec![
                new_fact("fact-prepared", call_prepared("call-1")),
                new_fact("fact-reply", reply(&["call-1"])),
            ],
        ))
        .await
        .unwrap();
    lease.fencing_token.0
}

#[tokio::test]
async fn reopen_restores_committed_facts_revision_and_fence() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let fence = admitted_with_reply(&store).await;
    let before = facts(&store, "turn-1").await;
    let revision_before = revision(&store, "turn-1", "run-1").await;
    drop(store);
    let reopened = sqlite_store_at(db.path());
    assert_eq!(facts(&reopened, "turn-1").await, before);
    assert_eq!(
        revision(&reopened, "turn-1", "run-1").await,
        revision_before
    );
    let snapshot = reopened
        .load(LoadRun {
            turn_id: TurnId::new("turn-1"),
            run_id: "run-1".into(),
        })
        .await
        .unwrap();
    assert_eq!(snapshot.handle.accepted_revision, 1);
    assert_eq!(snapshot.binding, binding());
    // The persisted fence still authorizes the current writer.
    reopened
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-after-reopen",
            fence,
            revision_before,
            vec![new_fact("fact-extra", call_prepared("call-2"))],
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn reopen_old_fence_is_stale_even_replaying_a_successful_operation() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-commit",
            lease.fencing_token.0,
            1,
            vec![new_fact("fact-prepared", call_prepared("call-1"))],
        ))
        .await
        .unwrap();
    store
        .resume(resume_request("turn-1", "run-1", "op-resume", 2))
        .await
        .unwrap();
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let replay = reopened
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-commit",
            lease.fencing_token.0,
            1,
            vec![new_fact("fact-prepared", call_prepared("call-1"))],
        ))
        .await
        .unwrap_err();
    assert_eq!(replay.code, KernelErrorCode::StaleRun);
    let fresh = reopened
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-new",
            lease.fencing_token.0,
            3,
            vec![new_fact("fact-other", call_prepared("call-2"))],
        ))
        .await
        .unwrap_err();
    assert_eq!(fresh.code, KernelErrorCode::StaleRun);
    assert_eq!(revision(&reopened, "turn-1", "run-1").await, 3);
    assert_eq!(facts(&reopened, "turn-1").await.len(), 3);
}

#[tokio::test]
async fn reopen_operation_idempotency_returns_the_original_receipt() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let request = commit_request(
        "turn-1",
        "run-1",
        "op-commit",
        lease.fencing_token.0,
        1,
        vec![new_fact("fact-prepared", call_prepared("call-1"))],
    );
    let first = store.commit(request.clone()).await.unwrap();
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let replay = reopened.commit(request).await.unwrap();
    assert_eq!(replay, first);
    assert_eq!(revision(&reopened, "turn-1", "run-1").await, 2);
    assert_eq!(facts(&reopened, "turn-1").await.len(), 2);
}

#[tokio::test]
async fn reopen_gate_receipt_is_fence_bound() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    let permit = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap();
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let replay = reopened
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap();
    assert_eq!(replay, permit);
    assert_eq!(
        revision(&reopened, "turn-1", "run-1").await,
        permit.gate_revision.0
    );
    let resumed = reopened
        .resume(resume_request(
            "turn-1",
            "run-1",
            "op-resume",
            permit.gate_revision.0,
        ))
        .await
        .unwrap();
    drop(reopened);
    let third = sqlite_store_at(db.path());
    let stale = third
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            permit.gate_revision.0,
        ))
        .await
        .unwrap_err();
    assert_eq!(stale.code, KernelErrorCode::StaleRun);
    let consumed = third
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            resumed.fencing_token.0,
            permit.gate_revision.0,
        ))
        .await
        .unwrap_err();
    assert_eq!(consumed.code, KernelErrorCode::GrantConsumed);
}

#[tokio::test]
async fn reopen_mirror_allow_persists_the_active_grant() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let fence = admitted_with_reply(&store).await;
    let receipt = store
        .apply(mirror_allow_write(
            "turn-1",
            "run-1",
            "call-1",
            grant("turn-1", "run-1", "call-1", "grant-1"),
            "op-mirror",
        ))
        .await
        .unwrap();
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let replay = reopened
        .apply(mirror_allow_write(
            "turn-1",
            "run-1",
            "call-1",
            grant("turn-1", "run-1", "call-1", "grant-1"),
            "op-mirror",
        ))
        .await
        .unwrap();
    assert_eq!(replay, receipt);
    // The mirrored Active grant survived the reopen and opens the gate.
    reopened
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            fence,
            receipt.turn_revision.0,
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn reopen_terminal_run_rejects_new_writes() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-terminal",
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
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let error = reopened
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-late",
            lease.fencing_token.0,
            2,
            vec![new_fact("fact-late", call_prepared("call-1"))],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::RunTerminated);
    let takeover = reopened
        .resume(resume_request("turn-1", "run-1", "op-resume", 2))
        .await
        .unwrap_err();
    assert_eq!(takeover.code, KernelErrorCode::RunTerminated);
    let snapshot = reopened
        .load(LoadRun {
            turn_id: TurnId::new("turn-1"),
            run_id: "run-1".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        snapshot.state,
        agent_runtime_contracts::agent_kernel::RunState::Terminated(RunTerminal::Completed)
    );
}

#[tokio::test]
async fn reopen_recovery_scan_lists_non_terminated_runs() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    admit(&store, "turn-a", "run-b", "op-admit").await;
    admit(&store, "turn-b", "run-a", "op-admit").await;
    let lease = admit(&store, "turn-c", "run-c", "op-admit").await;
    store
        .commit(commit_request(
            "turn-c",
            "run-c",
            "op-terminal",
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
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let all = reopened
        .scan_recovery(RecoveryScan {
            after: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(
        all.runs
            .iter()
            .map(|handle| handle.run_id.as_str())
            .collect::<Vec<&str>>(),
        vec!["run-a", "run-b"]
    );
    let first = reopened
        .scan_recovery(RecoveryScan {
            after: None,
            limit: 1,
        })
        .await
        .unwrap();
    assert_eq!(first.runs[0].run_id.as_str(), "run-a");
    assert_eq!(first.next, Some("run-a".into()));
}

#[tokio::test]
async fn reopen_barrier_passes_with_durable_evidence() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    let permit = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap();
    let outcome = succeeded_outcome("call-1", Some(permit.permit_id.as_str()));
    let result_digest = match &outcome {
        DurableFact::ToolOutcomeCommitted { result_digest, .. } => result_digest.clone(),
        other => panic!("unexpected payload: {other:?}"),
    };
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-outcome",
            lease.fencing_token.0,
            permit.gate_revision.0,
            vec![new_fact("fact-outcome", outcome)],
        ))
        .await
        .unwrap();
    let current = revision(&store, "turn-1", "run-1").await;
    let before = facts(&store, "turn-1").await.len();
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let receipt = reopened
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            lease.fencing_token.0,
            current,
            Some("fact-reply"),
            vec![local_evidence(
                "call-1",
                result_digest,
                Some(permit.permit_id.as_str()),
            )],
        ))
        .await
        .unwrap();
    assert_eq!(receipt.revision.0, current);
    assert_eq!(receipt.outcome_commit_seqs.len(), 1);
    assert_eq!(facts(&reopened, "turn-1").await.len(), before);
}

#[tokio::test]
async fn reopen_failed_batch_left_no_partial_state() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let mut broken = new_fact("fact-broken", call_prepared("call-2"));
    broken.payload_digest = test_digest("tampered");
    let error = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-batch",
            lease.fencing_token.0,
            1,
            vec![new_fact("fact-prepared", call_prepared("call-1")), broken],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
    drop(store);
    let reopened = sqlite_store_at(db.path());
    assert_eq!(revision(&reopened, "turn-1", "run-1").await, 1);
    assert_eq!(facts(&reopened, "turn-1").await.len(), 1);
    // The failed operation was never recorded: the same key commits cleanly.
    let receipt = reopened
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-batch",
            lease.fencing_token.0,
            1,
            vec![new_fact("fact-prepared", call_prepared("call-1"))],
        ))
        .await
        .unwrap();
    assert_eq!(receipt.committed_revision.0, 2);
}

#[tokio::test]
async fn two_instances_arbitrate_the_turn_head() {
    let db = temp_db();
    let alpha = sqlite_store_at(db.path());
    let beta = sqlite_store_at(db.path());
    admit(&alpha, "turn-1", "run-1", "op-admit").await;
    // The second connection sees the committed Turn, not an empty store.
    let missing = beta
        .admit(admit_request("turn-1", "run-2", "op-admit-2", None))
        .await
        .unwrap_err();
    assert_eq!(missing.code, KernelErrorCode::RevisionConflict);
    let drifted = beta
        .admit(admit_request("turn-1", "run-2", "op-admit-2", Some(99)))
        .await
        .unwrap_err();
    assert_eq!(drifted.code, KernelErrorCode::RevisionConflict);
    let stale_takeover = beta
        .resume(resume_request("turn-1", "run-1", "op-resume", 99))
        .await
        .unwrap_err();
    assert_eq!(stale_takeover.code, KernelErrorCode::RevisionConflict);
    let resumed = beta
        .resume(resume_request("turn-1", "run-1", "op-resume", 1))
        .await
        .unwrap();
    assert_eq!(resumed.fencing_token.0, 2);
    // The first connection's old fence is stale after the second took over.
    let stale = alpha
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-alpha",
            1,
            2,
            vec![new_fact("fact-alpha", call_prepared("call-1"))],
        ))
        .await
        .unwrap_err();
    assert_eq!(stale.code, KernelErrorCode::StaleRun);
    beta.commit(commit_request(
        "turn-1",
        "run-1",
        "op-beta",
        2,
        2,
        vec![new_fact("fact-beta", call_prepared("call-1"))],
    ))
    .await
    .unwrap();
    assert_eq!(revision(&alpha, "turn-1", "run-1").await, 3);
}

#[tokio::test]
async fn concurrent_connections_race_one_grant_to_a_single_permit() {
    let db = temp_db();
    let setup = sqlite_store_at(db.path());
    let (lease, mirror_revision) =
        setup_approved_call(&setup, "turn-1", "run-1", "call-1", "grant-1").await;
    drop(setup);
    let fence = lease.fencing_token.0;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for op in ["op-gate-a", "op-gate-b"] {
        let path = db.path();
        let start = barrier.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            let store = sqlite_store_at(path);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            start.wait();
            runtime.block_on(store.open_execution_gate(gate_request(
                "turn-1",
                "run-1",
                "call-1",
                "grant-1",
                op,
                fence,
                mirror_revision,
            )))
        }));
    }
    let mut permits = 0;
    let mut rejected = 0;
    for handle in handles {
        match handle.await.unwrap() {
            Ok(_) => permits += 1,
            Err(error) => {
                assert!(
                    error.code == KernelErrorCode::RevisionConflict
                        || error.code == KernelErrorCode::GrantConsumed,
                    "unexpected race error: {error:?}"
                );
                rejected += 1;
            }
        }
    }
    assert_eq!(permits, 1);
    assert_eq!(rejected, 1);
    let observer = sqlite_store_at(db.path());
    let permit_facts = facts(&observer, "turn-1")
        .await
        .into_iter()
        .filter(|envelope| envelope.fact.kind() == FactKind::ExecutionPermitted)
        .count();
    assert_eq!(permit_facts, 1);
}

/// Child-process entry of the cross-process case: with KERNEL_SDV_ROLE set the
/// test performs one writer role against KERNEL_SDV_DB and exits; without it
/// the same test orchestrates the children from the parent process.
#[tokio::test]
async fn cross_process_commit_takeover_and_stale_rejection() {
    let role = std::env::var("KERNEL_SDV_ROLE").ok();
    let path = std::env::var("KERNEL_SDV_DB").ok();
    if let (Some(role), Some(path)) = (role, path) {
        let store = sqlite_store_at(&path);
        match role.as_str() {
            "writer" => {
                store
                    .commit(commit_request(
                        "turn-1",
                        "run-1",
                        "op-child-commit",
                        1,
                        1,
                        vec![
                            new_fact("fact-prepared", call_prepared("call-1")),
                            new_fact("fact-reply", reply(&["call-1"])),
                        ],
                    ))
                    .await
                    .unwrap();
                let resumed = store
                    .resume(resume_request("turn-1", "run-1", "op-child-resume", 2))
                    .await
                    .unwrap();
                assert_eq!(resumed.fencing_token.0, 2);
            }
            "stale" => {
                let error = store
                    .commit(commit_request(
                        "turn-1",
                        "run-1",
                        "op-child-stale",
                        1,
                        3,
                        vec![new_fact("fact-stale", call_prepared("call-2"))],
                    ))
                    .await
                    .unwrap_err();
                assert_eq!(error.code, KernelErrorCode::StaleRun);
            }
            other => panic!("unknown child role: {other}"),
        }
        return;
    }
    let db = temp_db();
    let parent = sqlite_store_at(db.path());
    admit(&parent, "turn-1", "run-1", "op-admit").await;
    drop(parent);
    let exe = std::env::current_exe().unwrap();
    let output = std::process::Command::new(&exe)
        .arg("--exact")
        .arg("cross_process_commit_takeover_and_stale_rejection")
        .arg("--nocapture")
        .env("KERNEL_SDV_DB", db.path())
        .env("KERNEL_SDV_ROLE", "writer")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "writer child failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let reopened = sqlite_store_at(db.path());
    assert_eq!(revision(&reopened, "turn-1", "run-1").await, 3);
    let durable = facts(&reopened, "turn-1").await;
    assert_eq!(durable.len(), 4);
    assert_eq!(durable[3].fact.kind(), FactKind::RunResumed);
    drop(reopened);
    let stale = std::process::Command::new(&exe)
        .arg("--exact")
        .arg("cross_process_commit_takeover_and_stale_rejection")
        .arg("--nocapture")
        .env("KERNEL_SDV_DB", db.path())
        .env("KERNEL_SDV_ROLE", "stale")
        .output()
        .unwrap();
    assert!(
        stale.status.success(),
        "stale child failed: {}",
        String::from_utf8_lossy(&stale.stdout)
    );
    let final_store = sqlite_store_at(db.path());
    assert_eq!(revision(&final_store, "turn-1", "run-1").await, 3);
    assert_eq!(facts(&final_store, "turn-1").await.len(), 4);
    // The fence issued by the child process authorizes the parent writer.
    final_store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-parent-after-child",
            2,
            3,
            vec![new_fact("fact-parent", call_prepared("call-2"))],
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn reopen_mint_counters_never_reuse_permits_or_system_facts() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    let first = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate-1",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap();
    assert_eq!(first.permit_id.as_str(), "permit-1");
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let current = revision(&reopened, "turn-1", "run-1").await;
    reopened
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-reply-2",
            lease.fencing_token.0,
            current,
            vec![
                new_fact("fact-prepared-2", call_prepared("call-2")),
                new_fact("fact-reply-2", reply(&["call-2"])),
            ],
        ))
        .await
        .unwrap();
    let mirror_revision = mirror_allow(
        &reopened,
        "turn-1",
        "run-1",
        "call-2",
        "grant-2",
        "op-mirror-2",
    )
    .await;
    let second = reopened
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-2",
            "grant-2",
            "op-gate-2",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap();
    assert_eq!(second.permit_id.as_str(), "permit-2");
    // System fact identities keep increasing across the reopen as well.
    let system_seqs: Vec<u64> = facts(&reopened, "turn-1")
        .await
        .into_iter()
        .filter(|envelope| envelope.fact_id.as_str().starts_with("sysfact-"))
        .map(|envelope| {
            envelope
                .fact_id
                .as_str()
                .trim_start_matches("sysfact-")
                .parse()
                .unwrap()
        })
        .collect();
    assert!(system_seqs.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(system_seqs.len() >= 4);
}

#[tokio::test]
async fn reopen_unknown_outcome_and_resolution_stay_blocked() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    let permit = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap();
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-unknown",
            lease.fencing_token.0,
            permit.gate_revision.0,
            vec![new_fact(
                "fact-outcome",
                unknown_outcome("call-1", permit.permit_id.as_str()),
            )],
        ))
        .await
        .unwrap();
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-resolve",
            lease.fencing_token.0,
            permit.gate_revision.0 + 1,
            vec![new_fact(
                "fact-resolved",
                DurableFact::OutcomeResolved(OutcomeResolved {
                    schema_version: 1,
                    source_fact_id: "fact-outcome".into(),
                    turn_id: "turn-1".into(),
                    run_id: "run-1".into(),
                    call_id: "call-1".into(),
                    permit_id: permit.permit_id.as_str().into(),
                    resolved_outcome: ResolvedToolOutcome::Succeeded(ToolResultData {
                        content: serde_json::json!({"ok": true}),
                    }),
                    receipt_id: "receipt-1".to_string(),
                    receipt_digest: test_digest("receipt"),
                    resolution_operation_id: "op-resolution".into(),
                }),
            )],
        ))
        .await
        .unwrap();
    let current = revision(&store, "turn-1", "run-1").await;
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let blocked = reopened
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            lease.fencing_token.0,
            current,
            Some("fact-reply"),
            vec![],
        ))
        .await
        .unwrap_err();
    assert_eq!(blocked.code, KernelErrorCode::BarrierNeedsReconciliation);
    let durable = facts(&reopened, "turn-1").await;
    assert!(durable.iter().any(|envelope| matches!(
        &envelope.fact,
        DurableFact::ToolOutcomeCommitted {
            outcome: ToolOutcome::OutcomeUnknown(_),
            ..
        }
    )));
    assert!(
        durable
            .iter()
            .any(|envelope| matches!(&envelope.fact, DurableFact::OutcomeResolved(_)))
    );
}

#[tokio::test]
async fn reopen_publish_scan_resumes_from_a_commit_seq_position() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let fence = admitted_with_reply(&store).await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-extra",
            fence,
            2,
            vec![new_fact("fact-extra", call_prepared("call-2"))],
        ))
        .await
        .unwrap();
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let page = reopened
        .scan_publishable(PublishScan {
            turn_id: TurnId::new("turn-1"),
            after: Some(CommitSeq(1)),
            limit: 2,
        })
        .await
        .unwrap();
    assert_eq!(
        page.facts
            .iter()
            .map(|envelope| envelope.commit_seq.0)
            .collect::<Vec<u64>>(),
        vec![2, 3]
    );
    assert_eq!(page.next, Some(CommitSeq(3)));
    let rest = reopened
        .scan_publishable(PublishScan {
            turn_id: TurnId::new("turn-1"),
            after: page.next,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(
        rest.facts
            .iter()
            .map(|envelope| envelope.commit_seq.0)
            .collect::<Vec<u64>>(),
        vec![4]
    );
    assert_eq!(rest.next, None);
}

#[tokio::test]
async fn corrupt_durable_payload_fails_closed() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    admitted_with_reply(&store).await;
    drop(store);
    let raw = rusqlite::Connection::open(db.path()).unwrap();
    raw.execute(
        "UPDATE kernel_fact SET payload_json = '{' WHERE fact_id = 'fact-prepared'",
        [],
    )
    .unwrap();
    drop(raw);
    let reopened = sqlite_store_at(db.path());
    let error = reopened
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-1"),
            run_id: None,
            after_commit_seq: None,
            limit: 100,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::Internal);
}

#[tokio::test]
async fn migration_ledger_is_stable_across_reopen() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    admit(&store, "turn-1", "run-1", "op-admit").await;
    drop(store);
    let raw = rusqlite::Connection::open(db.path()).unwrap();
    raw.execute_batch(
        "DROP TRIGGER kernel_transcript_export_new_turn;
         DROP TRIGGER kernel_transcript_export_turn_advanced;
         DROP TABLE kernel_transcript_export_checkpoint;
         DELETE FROM kernel_schema_migrations WHERE version = 2;",
    )
    .unwrap();
    drop(raw);

    let reopened = sqlite_store_at(db.path());
    let turn = TurnId::new("turn-1");
    assert_eq!(facts(&reopened, "turn-1").await.len(), 1);
    assert_eq!(
        reopened.pending_transcript_exports(None, 1).unwrap(),
        vec![(turn.clone(), CommitSeq(1))]
    );
    assert_eq!(
        reopened
            .checkpoint_transcript_fact(&turn, CommitSeq(2))
            .unwrap_err()
            .code,
        KernelErrorCode::RevisionConflict
    );
    reopened
        .checkpoint_transcript_fact(&turn, CommitSeq(1))
        .unwrap();
    drop(reopened);

    let reopened = sqlite_store_at(db.path());
    assert_eq!(
        reopened.transcript_export_checkpoint(&turn).unwrap(),
        CommitSeq(1)
    );
    assert!(
        reopened
            .pending_transcript_exports(None, 1)
            .unwrap()
            .is_empty()
    );
    reopened
        .checkpoint_transcript_fact(&turn, CommitSeq(1))
        .unwrap();
    drop(reopened);
    let raw = rusqlite::Connection::open(db.path()).unwrap();
    let (count, version): (i64, i64) = raw
        .query_row(
            "SELECT COUNT(*), MAX(version) FROM kernel_schema_migrations",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(version, 2);
}

#[tokio::test]
async fn changed_migration_checksum_fails_closed() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    drop(store);
    let raw = rusqlite::Connection::open(db.path()).unwrap();
    raw.execute(
        "UPDATE kernel_schema_migrations SET checksum = 'tampered' WHERE version = 1",
        [],
    )
    .unwrap();
    drop(raw);
    let error = SqliteRunStore::open(db.path()).err().unwrap();
    assert_eq!(error.code, KernelErrorCode::SchemaUnsupported);
}

#[tokio::test]
async fn fence_high_water_is_monotonic_across_reopens() {
    let db = temp_db();
    let store = sqlite_store_at(db.path());
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    assert_eq!(lease.fencing_token.0, 1);
    let second = store
        .resume(resume_request("turn-1", "run-1", "op-resume-1", 1))
        .await
        .unwrap();
    assert_eq!(second.fencing_token.0, 2);
    drop(store);
    let reopened = sqlite_store_at(db.path());
    let third = reopened
        .resume(resume_request("turn-1", "run-1", "op-resume-2", 2))
        .await
        .unwrap();
    assert_eq!(third.fencing_token.0, 3);
    drop(reopened);
    let third_open = sqlite_store_at(db.path());
    let fourth = third_open
        .resume(resume_request("turn-1", "run-1", "op-resume-3", 3))
        .await
        .unwrap();
    assert_eq!(fourth.fencing_token.0, 4);
    // Replays of earlier takeovers never reactivate an old fence.
    let stale = third_open
        .resume(resume_request("turn-1", "run-1", "op-resume-1", 1))
        .await
        .unwrap_err();
    assert_eq!(stale.code, KernelErrorCode::StaleRun);
}
