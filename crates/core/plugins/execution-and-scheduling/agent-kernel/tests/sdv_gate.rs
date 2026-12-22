//! SDV: the execution gate mints at most one permit per grant, consumes the
//! grant atomically and keeps receipt idempotency fence-bound
//! (commit_and_recovery.md 3.2, storage_and_policy.md 3.6).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use core_contracts::agent_kernel::{
    ApprovalResolution, DurableFact, FactKind, KernelErrorCode, Timestamp,
};
use support::*;

sdv_dual!(
    gate_consumes_grant_with_two_contiguous_facts_and_one_revision,
    store,
    {
        let (lease, mirror_revision) =
            setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
        let before = facts(&store, "turn-1").await.len();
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
        assert_eq!(permit.grant_id.as_str(), "grant-1");
        assert_eq!(permit.fencing_token, lease.fencing_token);
        assert_eq!(permit.gate_revision.0, mirror_revision + 1);
        let facts = facts(&store, "turn-1").await;
        assert_eq!(facts.len(), before + 2);
        let grant_fact = &facts[before];
        let permit_fact = &facts[before + 1];
        assert_eq!(grant_fact.fact.kind(), FactKind::GrantConsumed);
        assert_eq!(permit_fact.fact.kind(), FactKind::ExecutionPermitted);
        assert_eq!(permit_fact.commit_seq.0, grant_fact.commit_seq.0 + 1);
        assert_eq!(permit.gate_commit_seq, permit_fact.commit_seq);
        assert_eq!(
            revision(&store, "turn-1", "run-1").await,
            mirror_revision + 1
        );
    }
);

sdv_dual!(
    gate_replay_same_fence_returns_original_permit_without_advance,
    store,
    {
        let (lease, mirror_revision) =
            setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
        let request = gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision,
        );
        let first = store.open_execution_gate(request.clone()).await.unwrap();
        let replay = store.open_execution_gate(request).await.unwrap();
        assert_eq!(replay, first);
        assert_eq!(
            revision(&store, "turn-1", "run-1").await,
            mirror_revision + 1
        );
    }
);

sdv_dual!(
    two_operations_competing_for_one_grant_yield_one_permit,
    store,
    {
        let (lease, mirror_revision) =
            setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
        store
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
        // The loser still planned from the pre-gate revision.
        let stale = store
            .open_execution_gate(gate_request(
                "turn-1",
                "run-1",
                "call-1",
                "grant-1",
                "op-gate-2",
                lease.fencing_token.0,
                mirror_revision,
            ))
            .await
            .unwrap_err();
        assert_eq!(stale.code, KernelErrorCode::RevisionConflict);
        // Re-reading the new revision still cannot consume the grant twice.
        let consumed = store
            .open_execution_gate(gate_request(
                "turn-1",
                "run-1",
                "call-1",
                "grant-1",
                "op-gate-2",
                lease.fencing_token.0,
                mirror_revision + 1,
            ))
            .await
            .unwrap_err();
        assert_eq!(consumed.code, KernelErrorCode::GrantConsumed);
        let permits = facts(&store, "turn-1")
            .await
            .into_iter()
            .filter(|envelope| envelope.fact.kind() == FactKind::ExecutionPermitted)
            .count();
        assert_eq!(permits, 1);
    }
);

// covers: AK-F-008, AK-F-009
sdv_dual!(revoked_grant_is_rejected_at_the_gate, store, {
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-revoke",
            lease.fencing_token.0,
            mirror_revision,
            vec![
                new_fact("fact-approval", approval_pending("call-1", "approval-1")),
                new_fact(
                    "fact-resolution",
                    DurableFact::ApprovalResolved {
                        approval_id: "approval-1".into(),
                        resolution: ApprovalResolution::Revoked,
                    },
                ),
            ],
        ))
        .await
        .unwrap();
    let error = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision + 1,
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::GrantRevoked);
});

// covers: AK-F-008, AK-F-009
sdv_dual!(expired_grant_is_rejected_at_the_gate, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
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
    let mut expired = grant("turn-1", "run-1", "call-1", "grant-1");
    expired.expires_at = Some(Timestamp("2020-01-01T00:00:00.000Z".to_string()));
    let mirror_revision = store
        .apply(mirror_allow_write(
            "turn-1",
            "run-1",
            "call-1",
            expired,
            "op-mirror",
        ))
        .await
        .unwrap()
        .turn_revision
        .0;
    let error = store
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
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::GrantExpired);
});

// covers: AK-F-008, AK-F-009
sdv_dual!(gate_requires_an_approved_call, store, {
    let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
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
    let error = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            2,
        ))
        .await
        .unwrap_err();
    // No mirrored Allow: the call never reached Approved (grant is unknown too).
    assert_eq!(error.code, KernelErrorCode::CallNotApproved);
});

// covers: AK-F-009, AK-F-008
sdv_dual!(gate_rejects_drifted_arguments_and_unknown_grants, store, {
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    let mut drifted = gate_request(
        "turn-1",
        "run-1",
        "call-1",
        "grant-1",
        "op-gate",
        lease.fencing_token.0,
        mirror_revision,
    );
    drifted.args_digest = test_digest("other-args");
    let error = store.open_execution_gate(drifted).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ArgumentsChanged);
    let unknown = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-unknown",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision,
        ))
        .await
        .unwrap_err();
    assert_eq!(unknown.code, KernelErrorCode::GrantNotFound);
});

// covers: AK-F-009, AK-F-012
sdv_dual!(gate_expected_revision_conflict_writes_nothing, store, {
    let (lease, mirror_revision) =
        setup_approved_call(&store, "turn-1", "run-1", "call-1", "grant-1").await;
    let before = facts(&store, "turn-1").await.len();
    let error = store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-1",
            "op-gate",
            lease.fencing_token.0,
            mirror_revision + 5,
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::RevisionConflict);
    assert_eq!(facts(&store, "turn-1").await.len(), before);
    assert_eq!(revision(&store, "turn-1", "run-1").await, mirror_revision);
});
