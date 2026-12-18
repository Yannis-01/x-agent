//! SDV: admit creates the execution attempt, issues the fence and keeps
//! admission idempotent (storage_and_policy.md 3.2).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use core_contracts::agent_kernel::{FactKind, KernelErrorCode, RunLimits};
use support::*;

sdv_dual!(admit_issues_fence_and_run_admitted_fact, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    assert_eq!(lease.fencing_token.0, 1);
    assert_eq!(lease.handle.accepted_revision, 1);
    assert_eq!(lease.binding, binding());
    let facts = facts(&store, "turn-1").await;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].fact.kind(), FactKind::RunAdmitted);
    assert_eq!(facts[0].commit_seq.0, 1);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 1);
});

sdv_dual!(admit_replay_same_digest_returns_original_lease, store, {
    let first = admit(&store, "turn-1", "run-1", "op-admit").await;
    let replay = store
        .admit(admit_request("turn-1", "run-1", "op-admit", None))
        .await
        .unwrap();
    assert!(replay.admission_replayed);
    assert_eq!(replay.handle, first.handle);
    assert_eq!(replay.fencing_token, first.fencing_token);
    assert_eq!(replay.binding, first.binding);
    assert_eq!(facts(&store, "turn-1").await.len(), 1);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 1);
});

sdv_dual!(admit_replay_different_digest_conflicts, store, {
    admit(&store, "turn-1", "run-1", "op-admit").await;
    let mut changed = admit_request("turn-1", "run-1", "op-admit", None);
    changed.request_digest = test_digest("different");
    let error = store.admit(changed).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::IdempotencyConflict);
    assert_eq!(facts(&store, "turn-1").await.len(), 1);
});

sdv_dual!(admit_rejects_invalid_run_limits, store, {
    let mut request = admit_request("turn-1", "run-1", "op-admit", None);
    request.binding.limits = RunLimits {
        max_turns: Some(0),
        max_total_tokens: None,
        total_time_ms: Some(1_000),
    };
    let error = store.admit(request).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidRunLimits);
    let mut unbounded = admit_request("turn-1", "run-1", "op-admit", None);
    unbounded.binding.limits = RunLimits {
        max_turns: None,
        max_total_tokens: Some(10),
        total_time_ms: None,
    };
    let error = store.admit(unbounded).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidRunLimits);
    assert!(facts(&store, "turn-1").await.is_empty());
});

sdv_dual!(
    admit_existing_turn_requires_matching_expected_revision,
    store,
    {
        admit(&store, "turn-1", "run-1", "op-admit").await;
        let missing = store
            .admit(admit_request("turn-1", "run-2", "op-admit-2", None))
            .await
            .unwrap_err();
        assert_eq!(missing.code, KernelErrorCode::RevisionConflict);
        let drifted = store
            .admit(admit_request("turn-1", "run-2", "op-admit-2", Some(99)))
            .await
            .unwrap_err();
        assert_eq!(drifted.code, KernelErrorCode::RevisionConflict);
        // The current Run must be terminated before a successor is admitted.
        let active = store
            .admit(admit_request("turn-1", "run-2", "op-admit-2", Some(1)))
            .await
            .unwrap_err();
        assert_eq!(active.code, KernelErrorCode::InvalidInput);
        store
            .commit(commit_request(
                "turn-1",
                "run-1",
                "op-terminal",
                1,
                1,
                vec![new_fact(
                    "fact-terminal",
                    core_contracts::agent_kernel::DurableFact::RunTerminal {
                        terminal: core_contracts::agent_kernel::RunTerminal::Completed,
                    },
                )],
            ))
            .await
            .unwrap();
        let successor = store
            .admit(admit_request("turn-1", "run-2", "op-admit-2", Some(2)))
            .await
            .unwrap();
        assert_eq!(successor.fencing_token.0, 2);
        assert_eq!(successor.handle.accepted_revision, 3);
    }
);

sdv_dual!(admit_new_turn_with_expected_revision_is_rejected, store, {
    let error = store
        .admit(admit_request("turn-1", "run-1", "op-admit", Some(0)))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
});

sdv_dual!(
    admit_initial_facts_share_one_revision_and_contiguous_seqs,
    store,
    {
        let mut request = admit_request("turn-1", "run-1", "op-admit", None);
        request.initial_facts = vec![new_fact("fact-prepared", call_prepared("call-1"))];
        let lease = store.admit(request).await.unwrap();
        assert_eq!(lease.handle.accepted_revision, 1);
        let facts = facts(&store, "turn-1").await;
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0].commit_seq.0, 1);
        assert_eq!(facts[1].commit_seq.0, 2);
        assert_eq!(facts[1].fact_id.as_str(), "fact-prepared");
        assert_eq!(revision(&store, "turn-1", "run-1").await, 1);
    }
);
