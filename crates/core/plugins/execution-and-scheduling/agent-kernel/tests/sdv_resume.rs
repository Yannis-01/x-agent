//! SDV: resume reissues a larger fence and invalidates every old-fence write
//! before any idempotent receipt lookup (storage_and_policy.md 3.3).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use core_contracts::agent_kernel::{
    DurableFact, FactKind, FencingToken, KernelErrorCode, RunTerminal,
};
use support::*;

sdv_dual!(
    resume_reissues_larger_fence_and_writes_run_resumed,
    store,
    {
        let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
        let resumed = store
            .resume(resume_request("turn-1", "run-1", "op-resume", 1))
            .await
            .unwrap();
        assert!(resumed.fencing_token.0 > lease.fencing_token.0);
        assert_eq!(resumed.handle.run_id.as_str(), "run-1");
        let facts = facts(&store, "turn-1").await;
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[1].fact.kind(), FactKind::RunResumed);
        match &facts[1].fact {
            DurableFact::RunResumed {
                fencing_token,
                source_revision,
            } => {
                assert_eq!(*fencing_token, resumed.fencing_token);
                assert_eq!(source_revision.0, 1);
            }
            other => panic!("unexpected fact: {other:?}"),
        }
        assert_eq!(revision(&store, "turn-1", "run-1").await, 2);
    }
);

sdv_dual!(
    old_fence_commit_is_stale_even_replaying_a_successful_operation,
    store,
    {
        let lease = admit(&store, "turn-1", "run-1", "op-admit").await;
        let committed = store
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
            .resume(resume_request(
                "turn-1",
                "run-1",
                "op-resume",
                committed.committed_revision.0,
            ))
            .await
            .unwrap();
        // Replaying the successful operation under the old fence is still StaleRun.
        let replay = store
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
        let fresh = store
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
        assert_eq!(revision(&store, "turn-1", "run-1").await, 3);
        // RunAdmitted + the committed fact + RunResumed; the stale writes added nothing.
        assert_eq!(facts(&store, "turn-1").await.len(), 3);
    }
);

// covers: AK-F-012, AK-F-013
sdv_dual!(old_fence_gate_is_stale_before_receipt_lookup, store, {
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
    let resumed = store
        .resume(resume_request(
            "turn-1",
            "run-1",
            "op-resume",
            permit.gate_revision.0,
        ))
        .await
        .unwrap();
    let stale = store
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
    // Under the new fence the same operation must not return an executable permit.
    let consumed = store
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
});

sdv_dual!(
    resume_replay_returns_original_until_a_later_takeover,
    store,
    {
        admit(&store, "turn-1", "run-1", "op-admit").await;
        let first = store
            .resume(resume_request("turn-1", "run-1", "op-resume-1", 1))
            .await
            .unwrap();
        let replay = store
            .resume(resume_request("turn-1", "run-1", "op-resume-1", 1))
            .await
            .unwrap();
        assert_eq!(replay, first);
        assert_eq!(revision(&store, "turn-1", "run-1").await, 2);
        let second = store
            .resume(resume_request("turn-1", "run-1", "op-resume-2", 2))
            .await
            .unwrap();
        assert!(second.fencing_token.0 > first.fencing_token.0);
        let stale_replay = store
            .resume(resume_request("turn-1", "run-1", "op-resume-1", 1))
            .await
            .unwrap_err();
        assert_eq!(stale_replay.code, KernelErrorCode::StaleRun);
    }
);

// covers: AK-F-003, AK-F-013
sdv_dual!(resume_terminated_run_is_rejected, store, {
    admit(&store, "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-terminal",
            1,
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
    let error = store
        .resume(resume_request("turn-1", "run-1", "op-resume", 2))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::RunTerminated);
});

// covers: AK-F-013, AK-F-012
sdv_dual!(resume_revision_conflict_keeps_fence, store, {
    admit(&store, "turn-1", "run-1", "op-admit").await;
    let error = store
        .resume(resume_request("turn-1", "run-1", "op-resume", 99))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::RevisionConflict);
    assert_eq!(facts(&store, "turn-1").await.len(), 1);
    let resumed = store
        .resume(resume_request("turn-1", "run-1", "op-resume", 1))
        .await
        .unwrap();
    assert_eq!(resumed.fencing_token, FencingToken(2));
});

// covers: AK-F-013
sdv_dual!(resume_rejects_binding_and_subject_drift, store, {
    admit(&store, "turn-1", "run-1", "op-admit").await;
    let mut wrong_binding = resume_request("turn-1", "run-1", "op-resume", 1);
    wrong_binding.binding_digest = test_digest("other-binding");
    let error = store.resume(wrong_binding).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::RunBindingChanged);
    let mut wrong_subject = resume_request("turn-1", "run-1", "op-resume", 1);
    wrong_subject.subject_digest = test_digest("other-subject");
    let error = store.resume(wrong_subject).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::SubjectChanged);
});
