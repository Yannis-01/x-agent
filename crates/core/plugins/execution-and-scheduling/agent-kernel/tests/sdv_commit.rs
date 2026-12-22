//! SDV: commit advances revision exactly once per batch, assigns contiguous
//! commit sequences and reconciles by operation_id (storage_and_policy.md 3.4).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use core_contracts::agent_kernel::{DurableFact, KernelErrorCode, RunTerminal};
use support::*;

sdv_dual!(
    multi_fact_batch_has_contiguous_seqs_and_one_revision_step,
    store,
    {
        let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
        let batch = vec![
            new_fact("fact-prepared-1", call_prepared("call-1")),
            new_fact("fact-prepared-2", call_prepared("call-2")),
            new_fact("fact-reply", reply(&["call-1", "call-2"])),
        ];
        let receipt = store
            .commit(commit_request(
                "turn-1",
                "run-1",
                "op-batch",
                lease.fencing_token.0,
                1,
                batch,
            ))
            .await
            .unwrap();
        assert_eq!(receipt.committed_revision.0, 2);
        assert_eq!(receipt.first_commit_seq.0, 2);
        assert_eq!(receipt.last_commit_seq.0, 4);
        assert_eq!(
            receipt
                .fact_ids
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<&str>>(),
            vec!["fact-prepared-1", "fact-prepared-2", "fact-reply"]
        );
        let facts = facts(&store, "turn-1").await;
        let seqs: Vec<u64> = facts.iter().map(|envelope| envelope.commit_seq.0).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        assert_eq!(revision(&store, "turn-1", "run-1").await, 2);
    }
);

// covers: AK-F-006, AK-F-012
sdv_dual!(commit_replay_same_digest_returns_original_receipt, store, {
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
    let replay = store.commit(request).await.unwrap();
    assert_eq!(replay, first);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 2);
    assert_eq!(facts(&store, "turn-1").await.len(), 2);
});

// covers: AK-F-006, AK-F-012
sdv_dual!(commit_replay_different_digest_conflicts, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let request = commit_request(
        "turn-1",
        "run-1",
        "op-commit",
        lease.fencing_token.0,
        1,
        vec![new_fact("fact-prepared", call_prepared("call-1"))],
    );
    store.commit(request).await.unwrap();
    let mut changed = commit_request(
        "turn-1",
        "run-1",
        "op-commit",
        lease.fencing_token.0,
        1,
        vec![new_fact("fact-prepared", call_prepared("call-1"))],
    );
    changed.request_digest = test_digest("different");
    let error = store.commit(changed).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::IdempotencyConflict);
    assert_eq!(facts(&store, "turn-1").await.len(), 2);
});

// covers: AK-F-006, AK-F-012
sdv_dual!(commit_expected_revision_conflict_writes_nothing, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let error = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-commit",
            lease.fencing_token.0,
            99,
            vec![new_fact("fact-prepared", call_prepared("call-1"))],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::RevisionConflict);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 1);
    assert_eq!(facts(&store, "turn-1").await.len(), 1);
});

sdv_dual!(
    failed_batch_leaves_no_partial_state_and_frees_the_operation,
    store,
    {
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
        assert_eq!(revision(&store, "turn-1", "run-1").await, 1);
        assert_eq!(facts(&store, "turn-1").await.len(), 1);
        // The failed operation was never recorded: the same key can commit cleanly.
        let receipt = store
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
);

// covers: AK-F-006
sdv_dual!(empty_batch_is_rejected, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let error = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-empty",
            lease.fencing_token.0,
            1,
            Vec::new(),
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
});

// covers: AK-F-012
sdv_dual!(duplicate_fact_id_inside_a_batch_is_rejected, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let error = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-dup",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-same", call_prepared("call-1")),
                new_fact("fact-same", call_prepared("call-2")),
            ],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
    assert_eq!(facts(&store, "turn-1").await.len(), 1);
});

// covers: AK-F-010, AK-F-012
sdv_dual!(second_base_outcome_for_one_call_is_rejected, store, {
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
            "op-outcome",
            lease.fencing_token.0,
            permit.gate_revision.0,
            vec![new_fact(
                "fact-outcome",
                succeeded_outcome("call-1", Some(permit.permit_id.as_str())),
            )],
        ))
        .await
        .unwrap();
    let error = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-outcome-2",
            lease.fencing_token.0,
            permit.gate_revision.0 + 1,
            vec![new_fact(
                "fact-outcome-2",
                succeeded_outcome("call-1", Some(permit.permit_id.as_str())),
            )],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
});

// covers: AK-F-003
sdv_dual!(conflicting_terminals_in_one_batch_are_rejected, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let error = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-terminals",
            lease.fencing_token.0,
            1,
            vec![
                new_fact(
                    "fact-terminal-1",
                    DurableFact::RunTerminal {
                        terminal: RunTerminal::Completed,
                    },
                ),
                new_fact(
                    "fact-terminal-2",
                    DurableFact::RunTerminal {
                        terminal: RunTerminal::Failed,
                    },
                ),
            ],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::InvalidInput);
    assert_eq!(facts(&store, "turn-1").await.len(), 1);
});

// covers: AK-F-012, AK-F-013
sdv_dual!(new_fence_after_resume_can_replay_the_old_commit, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
    let request = commit_request(
        "turn-1",
        "run-1",
        "op-commit",
        lease.fencing_token.0,
        1,
        vec![new_fact("fact-prepared", call_prepared("call-1"))],
    );
    let first = store.commit(request).await.unwrap();
    let resumed = store
        .resume(resume_request(
            "turn-1",
            "run-1",
            "op-resume",
            first.committed_revision.0,
        ))
        .await
        .unwrap();
    // The operation digest excludes the fence: the new worker recovers the receipt.
    let replay = store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-commit",
            resumed.fencing_token.0,
            99,
            vec![new_fact("fact-prepared", call_prepared("call-1"))],
        ))
        .await
        .unwrap();
    assert_eq!(replay, first);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 3);
});
