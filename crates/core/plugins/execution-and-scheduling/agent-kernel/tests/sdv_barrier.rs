//! SDV: the pre-send barrier is a consistent read joining local evidence with
//! durable outcomes; it never writes (commit_and_recovery.md 3.4).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_agent_kernel::digest;
use core_contracts::agent_kernel::{
    DurableFact, KernelErrorCode, OutcomeResolved, ResolvedToolOutcome, ToolOutcome, ToolResultData,
};
use support::*;

fn outcome_digest() -> core_contracts::agent_kernel::Digest {
    digest::tool_outcome_digest(&ToolOutcome::Succeeded(ToolResultData {
        content: serde_json::json!({"ok": true}),
    }))
    .unwrap()
}

async fn gated<S: RunStore + ExecutionGrantMirrorWriter>(store: &S) -> (String, u64, u64) {
    let (lease, mirror_revision) =
        setup_approved_call(store, "turn-1", "run-1", "call-1", "grant-1").await;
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
    (
        permit.permit_id.as_str().to_string(),
        permit.gate_revision.0,
        lease.fencing_token.0,
    )
}

sdv_dual!(
    barrier_success_freezes_revision_and_outcome_sequences_without_writing,
    store,
    {
        let (permit_id, gate_revision, fence) = gated(&store).await;
        store
            .commit(commit_request(
                "turn-1",
                "run-1",
                "op-outcome",
                fence,
                gate_revision,
                vec![new_fact(
                    "fact-outcome",
                    succeeded_outcome("call-1", Some(&permit_id)),
                )],
            ))
            .await
            .unwrap();
        let current = revision(&store, "turn-1", "run-1").await;
        let before = facts(&store, "turn-1").await.len();
        let receipt = store
            .assert_pre_send_barrier(barrier_request(
                "turn-1",
                "run-1",
                fence,
                current,
                Some("fact-reply"),
                vec![local_evidence("call-1", outcome_digest(), Some(&permit_id))],
            ))
            .await
            .unwrap();
        assert_eq!(receipt.revision.0, current);
        assert_eq!(receipt.reply_fact_id.unwrap().as_str(), "fact-reply");
        assert_eq!(receipt.binding_digest, binding_digest());
        assert_eq!(receipt.outcome_commit_seqs.len(), 1);
        assert_eq!(receipt.outcome_commit_seqs[0].0.as_str(), "call-1");
        assert_eq!(receipt.outcome_digests[0].1, outcome_digest());
        // The barrier appended nothing and advanced nothing.
        assert_eq!(facts(&store, "turn-1").await.len(), before);
        assert_eq!(revision(&store, "turn-1", "run-1").await, current);
    }
);

// covers: AK-F-011, AK-F-010
sdv_dual!(barrier_missing_outcome_is_unsatisfied, store, {
    let (_permit_id, gate_revision, fence) = gated(&store).await;
    let error = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence,
            gate_revision,
            Some("fact-reply"),
            vec![],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::BarrierUnsatisfied);
});

// covers: AK-F-011
sdv_dual!(barrier_digest_mismatch_is_unsatisfied, store, {
    let (permit_id, gate_revision, fence) = gated(&store).await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-outcome",
            fence,
            gate_revision,
            vec![new_fact(
                "fact-outcome",
                succeeded_outcome("call-1", Some(&permit_id)),
            )],
        ))
        .await
        .unwrap();
    let error = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence,
            gate_revision + 1,
            Some("fact-reply"),
            vec![local_evidence(
                "call-1",
                test_digest("wrong-result"),
                Some(&permit_id),
            )],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::BarrierUnsatisfied);
});

// covers: AK-F-011
sdv_dual!(barrier_permit_evidence_mismatch_is_unsatisfied, store, {
    let (permit_id, gate_revision, fence) = gated(&store).await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-outcome",
            fence,
            gate_revision,
            vec![new_fact(
                "fact-outcome",
                succeeded_outcome("call-1", Some(&permit_id)),
            )],
        ))
        .await
        .unwrap();
    // Missing permit evidence although the gate was crossed.
    let missing = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence,
            gate_revision + 1,
            Some("fact-reply"),
            vec![local_evidence("call-1", outcome_digest(), None)],
        ))
        .await
        .unwrap_err();
    assert_eq!(missing.code, KernelErrorCode::BarrierUnsatisfied);
    // A different permit id is equally rejected.
    let wrong = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence,
            gate_revision + 1,
            Some("fact-reply"),
            vec![local_evidence(
                "call-1",
                outcome_digest(),
                Some("permit-other"),
            )],
        ))
        .await
        .unwrap_err();
    assert_eq!(wrong.code, KernelErrorCode::BarrierUnsatisfied);
});

sdv_dual!(
    barrier_unknown_outcome_needs_reconciliation_even_after_resolution,
    store,
    {
        let (permit_id, gate_revision, fence) = gated(&store).await;
        store
            .commit(commit_request(
                "turn-1",
                "run-1",
                "op-outcome",
                fence,
                gate_revision,
                vec![new_fact(
                    "fact-outcome",
                    unknown_outcome("call-1", &permit_id),
                )],
            ))
            .await
            .unwrap();
        let unknown = store
            .assert_pre_send_barrier(barrier_request(
                "turn-1",
                "run-1",
                fence,
                gate_revision + 1,
                Some("fact-reply"),
                vec![local_evidence(
                    "call-1",
                    digest::tool_outcome_digest(&match unknown_outcome("call-1", &permit_id) {
                        DurableFact::ToolOutcomeCommitted { outcome, .. } => outcome,
                        other => panic!("unexpected payload: {other:?}"),
                    })
                    .unwrap(),
                    Some(&permit_id),
                )],
            ))
            .await
            .unwrap_err();
        assert_eq!(unknown.code, KernelErrorCode::BarrierNeedsReconciliation);
        // Append-only resolution still does not continue this Run: an explicit new
        // Run is required (commit_and_recovery.md 3.7).
        store
            .commit(commit_request(
                "turn-1",
                "run-1",
                "op-resolve",
                fence,
                gate_revision + 1,
                vec![new_fact(
                    "fact-resolved",
                    DurableFact::OutcomeResolved(OutcomeResolved {
                        schema_version: 1,
                        source_fact_id: "fact-outcome".into(),
                        turn_id: "turn-1".into(),
                        run_id: "run-1".into(),
                        call_id: "call-1".into(),
                        permit_id: permit_id.as_str().into(),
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
        let still_blocked = store
            .assert_pre_send_barrier(barrier_request(
                "turn-1",
                "run-1",
                fence,
                gate_revision + 2,
                Some("fact-reply"),
                vec![],
            ))
            .await
            .unwrap_err();
        assert_eq!(
            still_blocked.code,
            KernelErrorCode::BarrierNeedsReconciliation
        );
    }
);

// covers: AK-F-011, AK-F-012
sdv_dual!(barrier_stale_fence_and_revision_conflict, store, {
    let (_permit_id, gate_revision, fence) = gated(&store).await;
    let stale = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence + 1,
            gate_revision,
            None,
            vec![],
        ))
        .await
        .unwrap_err();
    assert_eq!(stale.code, KernelErrorCode::StaleRun);
    let conflict = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence,
            gate_revision + 9,
            None,
            vec![],
        ))
        .await
        .unwrap_err();
    assert_eq!(conflict.code, KernelErrorCode::RevisionConflict);
});

sdv_dual!(
    barrier_first_model_step_of_a_new_run_passes_without_reply,
    store,
    {
        let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
        let receipt = store
            .assert_pre_send_barrier(barrier_request(
                "turn-1",
                "run-1",
                lease.fencing_token.0,
                lease.handle.accepted_revision,
                None,
                vec![],
            ))
            .await
            .unwrap();
        assert!(receipt.reply_fact_id.is_none());
        assert!(receipt.outcome_commit_seqs.is_empty());
        assert!(receipt.outcome_digests.is_empty());
    }
);

// covers: AK-F-011
sdv_dual!(barrier_missing_local_evidence_is_unsatisfied, store, {
    let (permit_id, gate_revision, fence) = gated(&store).await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-outcome",
            fence,
            gate_revision,
            vec![new_fact(
                "fact-outcome",
                succeeded_outcome("call-1", Some(&permit_id)),
            )],
        ))
        .await
        .unwrap();
    let error = store
        .assert_pre_send_barrier(barrier_request(
            "turn-1",
            "run-1",
            fence,
            gate_revision + 1,
            Some("fact-reply"),
            vec![],
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::BarrierUnsatisfied);
});
