//! SDV: the restricted grant mirror advances revision without commit_seq,
//! fails closed on drift and never revives terminal decisions
//! (storage_and_policy.md 3.5).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::agent_kernel::PolicyDecision;
use core_contracts::agent_kernel::{
    ApprovalRef, DenialFact, DenialReason, DurableFact, KernelErrorCode, RunTerminal,
};
use support::*;

async fn prepared<S: RunStore + ExecutionGrantMirrorWriter>(store: &S) -> u64 {
    let lease = admit(store, "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-reply",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-prepared", call_prepared("call-1")),
                new_fact("fact-reply", reply(&["call-1"])),
            ],
        ))
        .await
        .unwrap();
    lease.handle.accepted_revision
}

// covers: AK-F-009, AK-F-012
sdv_dual!(mirror_allow_advances_revision_without_commit_seq, store, {
    prepared(&store).await;
    let before = facts(&store, "turn-1").await.len();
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
    assert_eq!(receipt.turn_revision.0, 3);
    assert_eq!(facts(&store, "turn-1").await.len(), before);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 3);
});

// covers: AK-F-009, AK-F-012
sdv_dual!(mirror_replay_same_digest_returns_original_receipt, store, {
    prepared(&store).await;
    let write = mirror_allow_write(
        "turn-1",
        "run-1",
        "call-1",
        grant("turn-1", "run-1", "call-1", "grant-1"),
        "op-mirror",
    );
    let first = store.apply(write.clone()).await.unwrap();
    let replay = store.apply(write).await.unwrap();
    assert_eq!(replay, first);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 3);
});

// covers: AK-F-009, AK-F-012
sdv_dual!(mirror_same_operation_different_digest_conflicts, store, {
    prepared(&store).await;
    let write = mirror_allow_write(
        "turn-1",
        "run-1",
        "call-1",
        grant("turn-1", "run-1", "call-1", "grant-1"),
        "op-mirror",
    );
    store.apply(write).await.unwrap();
    let mut changed = mirror_allow_write(
        "turn-1",
        "run-1",
        "call-1",
        grant("turn-1", "run-1", "call-1", "grant-1"),
        "op-mirror",
    );
    changed.request_digest = test_digest("different");
    let error = store.apply(changed).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::IdempotencyConflict);
});

// covers: AK-F-008, AK-F-009
sdv_dual!(mirror_deny_blocks_the_gate, store, {
    prepared(&store).await;
    let deny = agent_runtime_contracts::agent_kernel::GrantMirrorWrite {
        decision_request: decision_request("turn-1", "run-1", "call-1"),
        decision: PolicyDecision::Deny(DenialFact {
            reason: DenialReason::Rejected,
            message: "denied".to_string(),
        }),
        operation_id: "op-deny".into(),
        request_digest: test_digest("mirror:deny"),
    };
    let receipt = store.apply(deny).await.unwrap();
    let error = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            1,
            receipt.turn_revision.0,
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::CallNotApproved);
});

// covers: AK-F-008, AK-F-009
sdv_dual!(mirror_pending_supersedes_an_active_grant, store, {
    prepared(&store).await;
    mirror_allow(&store, "turn-1", "run-1", "call-1", "grant-1", "op-mirror").await;
    let pending = agent_runtime_contracts::agent_kernel::GrantMirrorWrite {
        decision_request: decision_request("turn-1", "run-1", "call-1"),
        decision: PolicyDecision::NeedApproval(ApprovalRef {
            approval_id: "approval-1".into(),
            turn_id: "turn-1".into(),
            run_id: "run-1".into(),
            call_id: "call-1".into(),
            args_digest: test_digest("args"),
            tool_binding_digest: test_digest("tool-binding"),
            requested_at: ts(),
        }),
        operation_id: "op-pending".into(),
        request_digest: test_digest("mirror:pending"),
    };
    let receipt = store.apply(pending).await.unwrap();
    let error = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            1,
            receipt.turn_revision.0,
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::GrantRevoked);
});

// covers: AK-F-008, AK-F-012
sdv_dual!(mirror_late_answer_of_an_old_run_is_stale, store, {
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
    store
        .admit(admit_request("turn-1", "run-2", "op-admit-2", Some(2)))
        .await
        .unwrap();
    // The old Run never prepared this call; even so the stale-run check fires first.
    let error = store
        .apply(mirror_allow_write(
            "turn-1",
            "run-1",
            "call-1",
            grant("turn-1", "run-1", "call-1", "grant-1"),
            "op-mirror",
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::StaleRun);
});

// covers: AK-F-009, AK-F-008
sdv_dual!(mirror_rejects_argument_drift, store, {
    prepared(&store).await;
    let mut write = mirror_allow_write(
        "turn-1",
        "run-1",
        "call-1",
        grant("turn-1", "run-1", "call-1", "grant-1"),
        "op-mirror",
    );
    write.decision_request.args_digest = test_digest("other-args");
    let error = store.apply(write).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ArgumentsChanged);
    assert_eq!(revision(&store, "turn-1", "run-1").await, 2);
});
