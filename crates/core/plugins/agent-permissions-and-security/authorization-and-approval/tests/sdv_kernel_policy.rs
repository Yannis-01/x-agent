//! SDV: AgentKernel v1 PolicyService adapter — permission side of AK-AC-04/05/06/16.
//! Pending never opens the gate, changed arguments are rejected, a late old-Run
//! answer is StaleRun, an unconfirmed mirror never reports Allow, grants are
//! one-shot and bound, and revocation/expiry/consumption never revive. The mirror
//! backend is PR-4's MemoryRunStore / SqliteRunStore.

#[macro_use]
#[path = "support/kernel_policy.rs"]
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::PolicyDecision;
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityRestriction, RiskLevel};
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    ApprovalLedger, ApprovalRecord, ApprovalState, KernelPolicyAdapter, KernelPolicyAssembly,
    MemoryApprovalLedger,
};
use core_contracts::ApprovalId;
use core_contracts::agent_kernel::{
    ApprovalResolution, CallId, DurableFact, GrantKind, KernelErrorCode, RunTerminal,
};
use support::*;

sdv_policy!(
    approval_replay_reconnects_before_kernel_waiting_commit,
    store,
    {
        let h = harness(store, RiskLevel::High).await;
        let request = decision_request("turn-1", "run-1", "call-1");
        let first = h
            .adapter
            .decide(request.clone())
            .await
            .expect("first approval");
        let second = h
            .adapter
            .decide(request)
            .await
            .expect("reconnected approval");
        match (first, second) {
            (PolicyDecision::NeedApproval(first), PolicyDecision::NeedApproval(second)) => {
                assert_eq!(
                    first, second,
                    "a replay must retain approval identity and request time"
                );
            }
            other => panic!("expected the same pending approval: {other:?}"),
        }
    }
);

sdv_policy!(allow_issues_bound_once_grant_and_opens_gate, store, {
    let h = harness(store, RiskLevel::Low).await;
    let decision = h
        .adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap();
    let grant = match decision {
        PolicyDecision::Allow(grant) => grant,
        other => panic!("expected Allow, got {other:?}"),
    };
    assert_eq!(grant.kind, GrantKind::Once);
    assert_eq!(grant.turn_id.as_str(), "turn-1");
    assert_eq!(grant.run_id.as_str(), "run-1");
    assert_eq!(grant.call_id, CallId::new("call-1"));
    assert_eq!(grant.args_digest, test_digest("args"));
    assert_eq!(grant.tool_binding_digest, test_digest("tool-binding"));
    assert_eq!(grant.subject_digest, binding().subject_digest);
    assert_eq!(grant.policy_generation, 1);
    assert_eq!(
        grant.permission_boundary_digest,
        binding().permission_boundary_digest
    );
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let permit = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            grant.grant_id.as_str(),
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap();
    assert_eq!(permit.grant_id, grant.grant_id);
});

sdv_policy!(deny_rule_blocks_gate, store, {
    let h = harness(store, RiskLevel::Low).await;
    h.gateway
        .lock()
        .unwrap()
        .restrict_capability("tool-exec", CapabilityRestriction::Deny);
    let decision = h
        .adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap();
    assert!(matches!(decision, PolicyDecision::Deny(_)));
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let error = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-x",
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error.code,
        KernelErrorCode::CallNotApproved | KernelErrorCode::GrantNotFound
    ));
});

sdv_policy!(pending_approval_does_not_open_gate, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    let resolution = h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-resolve"))
        .await
        .unwrap();
    assert!(matches!(resolution, ApprovalResolution::Pending));
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let error = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-x",
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error.code,
        KernelErrorCode::CallNotApproved | KernelErrorCode::GrantNotFound
    ));
});

sdv_policy!(approved_approval_opens_gate, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter
        .record_decision(&approval.approval_id, ApprovalState::Approved, "idem-a")
        .await
        .unwrap();
    let resolution = h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-resolve"))
        .await
        .unwrap();
    let grant = match resolution {
        ApprovalResolution::Approved(grant) => *grant,
        other => panic!("expected Approved, got {other:?}"),
    };
    assert_eq!(grant.kind, GrantKind::Once);
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let permit = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            grant.grant_id.as_str(),
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap();
    assert_eq!(permit.grant_id, grant.grant_id);
});

sdv_policy!(changed_arguments_rejected, store, {
    let h = harness(store, RiskLevel::Low).await;
    let mut request = decision_request("turn-1", "run-1", "call-1");
    request.args_digest = test_digest("other-args");
    let error = h.adapter.decide(request).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ArgumentsChanged);
});

sdv_policy!(late_old_run_answer_is_stale, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    h.store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-term",
            h.lease.fencing_token.0,
            rev,
            vec![new_fact(
                "fact-term",
                DurableFact::RunTerminal {
                    terminal: RunTerminal::Completed,
                },
            )],
        ))
        .await
        .unwrap();
    let rev2 = revision(h.store.as_ref(), "turn-1", "run-1").await;
    h.store
        .admit(admit_request("turn-1", "run-2", "op-admit-2", Some(rev2)))
        .await
        .unwrap();
    let error = h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-late"))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::StaleRun);
});

sdv_policy!(revoked_grant_cannot_be_revived, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter
        .record_decision(&approval.approval_id, ApprovalState::Approved, "idem-a")
        .await
        .unwrap();
    h.adapter
        .revoke(&approval.approval_id, "idem-r")
        .await
        .unwrap();
    let resolution = h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-r"))
        .await
        .unwrap();
    assert!(matches!(resolution, ApprovalResolution::Revoked));
    let error = h
        .adapter
        .record_decision(&approval.approval_id, ApprovalState::Approved, "idem-late")
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ApprovalDenied);
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let gate_error = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-x",
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        gate_error.code,
        KernelErrorCode::CallNotApproved
            | KernelErrorCode::GrantRevoked
            | KernelErrorCode::GrantNotFound
    ));
});

sdv_policy!(expired_approval_cannot_be_revived, store, {
    let ledger = Arc::new(MemoryApprovalLedger::new());
    ledger
        .create(&ApprovalRecord {
            session_id: None,
            tool_name: None,
            approval_id: ApprovalId::new("approval-expired"),
            request: decision_request("turn-1", "run-1", "call-1"),
            expires_at: 0,
            requested_at: ts(),
            state: ApprovalState::Pending,
            idempotency_key: None,
            decision_digest: None,
            denial_message: None,
        })
        .unwrap();
    let h = harness_with_ledger(store, RiskLevel::High, ledger).await;
    let resolution = h
        .adapter
        .resolve(resolve_request(
            &ApprovalId::new("approval-expired"),
            "op-e",
        ))
        .await
        .unwrap();
    assert!(matches!(resolution, ApprovalResolution::Expired));
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let gate_error = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            "grant-x",
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        gate_error.code,
        KernelErrorCode::CallNotApproved
            | KernelErrorCode::GrantExpired
            | KernelErrorCode::GrantNotFound
    ));
});

sdv_policy!(consumed_grant_cannot_open_second_gate, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter
        .record_decision(&approval.approval_id, ApprovalState::Approved, "idem-a")
        .await
        .unwrap();
    let grant = match h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-r"))
        .await
        .unwrap()
    {
        ApprovalResolution::Approved(grant) => *grant,
        other => panic!("expected Approved, got {other:?}"),
    };
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    h.store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            grant.grant_id.as_str(),
            "op-gate",
            h.lease.fencing_token.0,
            rev,
        ))
        .await
        .unwrap();
    let again = h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-r2"))
        .await
        .unwrap();
    assert!(matches!(again, ApprovalResolution::Approved(_)));
    let rev2 = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let error = h
        .store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            grant.grant_id.as_str(),
            "op-gate-2",
            h.lease.fencing_token.0,
            rev2,
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::GrantConsumed);
});

sdv_policy!(denial_feedback_is_persisted_with_the_decision, store, {
    let ledger = Arc::new(MemoryApprovalLedger::new());
    let h = harness_with_ledger(store, RiskLevel::High, ledger.clone()).await;
    let approval = need_approval(&h).await;
    h.adapter
        .record_decision_with_feedback(
            &approval.approval_id,
            ApprovalState::Denied,
            "idem-feedback",
            Some("use the scratch directory instead"),
        )
        .await
        .unwrap();
    let record = ledger
        .load(&approval.approval_id)
        .unwrap()
        .expect("approval record");
    assert_eq!(
        record.denial_message.as_deref(),
        Some("use the scratch directory instead")
    );
});


sdv_policy!(denial_without_feedback_keeps_default_message, store, {
    let ledger = Arc::new(MemoryApprovalLedger::new());
    let h = harness_with_ledger(store, RiskLevel::High, ledger.clone()).await;
    let approval = need_approval(&h).await;
    h.adapter
        .record_decision(&approval.approval_id, ApprovalState::Denied, "idem-plain")
        .await
        .unwrap();
    let record = ledger
        .load(&approval.approval_id)
        .unwrap()
        .expect("approval record");
    assert_eq!(record.denial_message, None);
});

sdv_policy!(denied_approval_is_terminal, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter
        .record_decision(&approval.approval_id, ApprovalState::Denied, "idem-d")
        .await
        .unwrap();
    let resolution = h
        .adapter
        .resolve(resolve_request(&approval.approval_id, "op-d"))
        .await
        .unwrap();
    assert!(matches!(resolution, ApprovalResolution::Denied));
    let error = h
        .adapter
        .record_decision(&approval.approval_id, ApprovalState::Approved, "idem-late")
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ApprovalDenied);
});

sdv_policy!(resolve_unknown_approval_fails_closed, store, {
    let h = harness(store, RiskLevel::High).await;
    let error = h
        .adapter
        .resolve(resolve_request(&ApprovalId::new("missing"), "op-x"))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ApprovalUnavailable);
});

sdv_policy!(unregistered_permission_denies, store, {
    let gateway = empty_gateway();
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store.clone();
    let adapter = adapter_with(
        gateway,
        Arc::new(MemoryApprovalLedger::new()),
        writer,
        RiskLevel::Low,
    );
    let lease = prepared(store.as_ref()).await;
    let decision = adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap();
    assert!(matches!(decision, PolicyDecision::Deny(_)));
    let _ = lease;
});

#[tokio::test]
async fn mirror_unconfirmed_reports_policy_unavailable() {
    let adapter = adapter_with(
        gateway(),
        Arc::new(MemoryApprovalLedger::new()),
        Arc::new(FailingWriter),
        RiskLevel::Low,
    );
    let error = adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::PolicyUnavailable);
}

/// 跨实现信封一致性：授权适配的 grant identity／镜像请求摘要必须等于
/// agent-kernel 参考 domain_digest 对同一 {domain,schema_version,payload}
/// 信封的计算（候选默认 schema_version=1，candidate_pending_freeze）。
/// 证明私有适配实现与共享正本算法一致；不声称已冻结。
sdv_policy!(policy_digests_match_agent_kernel_envelope, store, {
    use agent_runtime_contracts::agent_kernel::{GrantMirrorReceipt, GrantMirrorWrite};
    use codeagent_plugin_agent_kernel::digest;
    use core_contracts::agent_kernel::KernelError;
    use futures_util::future::BoxFuture;
    use std::sync::Mutex;

    /// 捕获镜像写后转发真实存储，暴露适配私有摘要的可观测值。
    struct CapturingWriter<S> {
        inner: Arc<S>,
        captured: Arc<Mutex<Vec<GrantMirrorWrite>>>,
    }
    impl<S: ExecutionGrantMirrorWriter + Send + Sync + 'static> ExecutionGrantMirrorWriter
        for CapturingWriter<S>
    {
        fn apply<'a>(
            &'a self,
            request: GrantMirrorWrite,
        ) -> BoxFuture<'a, Result<GrantMirrorReceipt, KernelError>> {
            Box::pin(async move {
                let receipt = self.inner.apply(request.clone()).await?;
                self.captured.lock().unwrap().push(request);
                Ok(receipt)
            })
        }
    }

    let captured = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::new(CapturingWriter {
        inner: store.clone(),
        captured: captured.clone(),
    });
    let adapter = adapter_with(
        gateway(),
        Arc::new(MemoryApprovalLedger::new()),
        writer,
        RiskLevel::Low,
    );
    let _lease = prepared(store.as_ref()).await;
    let request = decision_request("turn-1", "run-1", "call-1");
    let decision = adapter.decide(request.clone()).await.unwrap();
    let grant = match decision {
        PolicyDecision::Allow(grant) => grant,
        other => panic!("expected Allow, got {other:?}"),
    };

    // grant identity 信封（approval_id=None → null）；候选默认 schema_version=1。
    let identity_payload = serde_json::json!({
        "approval_id": serde_json::Value::Null,
        "turn_id": request.turn_id,
        "run_id": request.run_id,
        "call_id": request.call_id,
        "subject_digest": request.subject_digest,
        "args_digest": request.args_digest,
        "tool_binding_digest": request.tool_binding_digest,
        "policy_generation": request.policy_generation,
        "permission_boundary_digest": request.permission_boundary_digest,
    });
    let expected_identity = digest::domain_digest(
        "agent_kernel.grant_identity.v1",
        digest::CANDIDATE_SCHEMA_VERSION,
        &identity_payload,
    )
    .unwrap();
    assert_eq!(
        grant.grant_id.as_str(),
        format!("grant-{}", expected_identity.value)
    );

    // 镜像写请求摘要：同一信封算法，payload 为捕获的真实决策请求。
    let write = captured
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("mirror write captured");
    let mirror_payload = serde_json::json!({
        "decision_request": write.decision_request,
        "decision": write.decision,
        "operation_id": write.operation_id,
    });
    let expected_mirror = digest::domain_digest(
        "agent_kernel.grant_mirror_write.v1",
        digest::CANDIDATE_SCHEMA_VERSION,
        &mirror_payload,
    )
    .unwrap();
    assert_eq!(write.request_digest.value, expected_mirror.value);
});
#[tokio::test]
async fn legacy_runtime_permission_tool_receives_only_a_scheduling_grant() {
    let store = Arc::new(MemoryRunStore::new());
    let lease = prepared(store.as_ref()).await;
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store.clone();
    let adapter = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        // Deliberately no business capability and no gateway permission. A
        // legacy tool must not be rejected by this unrelated policy boundary.
        gateway: empty_gateway(),
        ledger: Arc::new(MemoryApprovalLedger::new()),
        writer,
        tools: BTreeMap::new(),
        legacy_permission_tools: BTreeSet::from([test_digest("tool-binding").value]),
        // The runtime has already allowed this call; policy only issues the scheduling grant.
        tool_verdict: Some(Arc::new(|_, _| {
            Ok(codeagent_plugin_authorization_and_approval::kernel_policy::ToolPermissionVerdict::Allow)
        })),
    });
    let decision = adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap();
    let grant = match decision {
        PolicyDecision::Allow(grant) => grant,
        other => panic!("expected scheduling grant, got {other:?}"),
    };
    assert_eq!(grant.kind, GrantKind::Once);
    assert_eq!(grant.args_digest, test_digest("args"));
    let revision = revision(store.as_ref(), "turn-1", "run-1").await;
    store
        .open_execution_gate(gate_request(
            "turn-1",
            "run-1",
            "call-1",
            grant.grant_id.as_str(),
            "op-legacy-gate",
            lease.fencing_token.0,
            revision,
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn legacy_ask_context_survives_reopen_and_approval_has_no_calendar_overflow() {
    use codeagent_plugin_authorization_and_approval::kernel_policy::{
        SqliteApprovalLedger, ToolPermissionVerdict,
    };
    let db = temp_db();
    let path = db.path();
    let ledger = Arc::new(SqliteApprovalLedger::open(&path).unwrap());
    let store = Arc::new(MemoryRunStore::new());
    prepared(store.as_ref()).await;
    let adapter = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: empty_gateway(),
        ledger: ledger.clone(),
        writer: store,
        tools: Default::default(),
        legacy_permission_tools: BTreeSet::from([test_digest("tool-binding").value]),
        tool_verdict: Some(Arc::new(|run, call| {
            assert_eq!(run.as_str(), "run-1");
            assert_eq!(call.as_str(), "call-1");
            Ok(ToolPermissionVerdict::Ask {
                session_id: Some("session-1".into()),
                tool_name: "tool-a".into(),
            })
        })),
    });
    let decision = adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap();
    let PolicyDecision::NeedApproval(approval) = decision else {
        panic!("Ask must park");
    };
    let reopened = SqliteApprovalLedger::open(&path).unwrap();
    let pending = reopened.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].approval_id, approval.approval_id);
    assert_eq!(pending[0].session_id.as_deref(), Some("session-1"));
    assert_eq!(pending[0].tool_name.as_deref(), Some("tool-a"));
    adapter
        .record_decision(&approval.approval_id, ApprovalState::Approved, "approve")
        .await
        .unwrap();
    let resolution = adapter
        .resolve(resolve_request(&approval.approval_id, "resolve"))
        .await
        .unwrap();
    let ApprovalResolution::Approved(grant) = resolution else {
        panic!("expected approved grant");
    };
    assert!(
        grant.expires_at.is_none(),
        "no-deadline sentinel is not an RFC3339 date"
    );
    assert!(reopened.pending().unwrap().is_empty());
    assert!(
        adapter
            .record_decision(&approval.approval_id, ApprovalState::Denied, "reverse")
            .await
            .is_err()
    );
}
