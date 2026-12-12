//! SDV: AgentKernel v1 PolicyService adapter — permission side of AK-AC-04/05/06/16.
//! Pending never opens the gate, changed arguments are rejected, a late old-Run
//! answer is StaleRun, an unconfirmed mirror never reports Allow, grants are
//! one-shot and bound, and revocation/expiry/consumption never revive. The mirror
//! backend is PR-4's MemoryRunStore / SqliteRunStore.

#[macro_use]
#[path = "support/kernel_policy.rs"]
mod support;

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::PolicyDecision;
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityRestriction, RiskLevel};
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    ApprovalLedger, ApprovalRecord, ApprovalState, MemoryApprovalLedger,
};
use core_contracts::ApprovalId;
use core_contracts::agent_kernel::{
    ApprovalResolution, CallId, DurableFact, GrantKind, KernelErrorCode, RunTerminal,
};
use support::*;

sdv_policy!(allow_issues_bound_once_grant_and_opens_gate, store, {
    let h = harness(store, RiskLevel::Low).await;
    let decision = h.adapter.decide(decision_request("turn-1", "run-1", "call-1")).await.unwrap();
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
    assert_eq!(grant.permission_boundary_digest, binding().permission_boundary_digest);
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let permit = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", grant.grant_id.as_str(), "op-gate",
        h.lease.fencing_token.0, rev,
    )).await.unwrap();
    assert_eq!(permit.grant_id, grant.grant_id);
});

sdv_policy!(deny_rule_blocks_gate, store, {
    let h = harness(store, RiskLevel::Low).await;
    h.gateway.lock().unwrap().restrict_capability("tool-exec", CapabilityRestriction::Deny);
    let decision = h.adapter.decide(decision_request("turn-1", "run-1", "call-1")).await.unwrap();
    assert!(matches!(decision, PolicyDecision::Deny(_)));
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let error = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", "grant-x", "op-gate", h.lease.fencing_token.0, rev,
    )).await.unwrap_err();
    assert!(matches!(error.code, KernelErrorCode::CallNotApproved | KernelErrorCode::GrantNotFound));
});

sdv_policy!(pending_approval_does_not_open_gate, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    let resolution = h.adapter.resolve(resolve_request(&approval.approval_id, "op-resolve")).await.unwrap();
    assert!(matches!(resolution, ApprovalResolution::Pending));
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let error = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", "grant-x", "op-gate", h.lease.fencing_token.0, rev,
    )).await.unwrap_err();
    assert!(matches!(error.code, KernelErrorCode::CallNotApproved | KernelErrorCode::GrantNotFound));
});

sdv_policy!(approved_approval_opens_gate, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter.record_decision(&approval.approval_id, ApprovalState::Approved, "idem-a").await.unwrap();
    let resolution = h.adapter.resolve(resolve_request(&approval.approval_id, "op-resolve")).await.unwrap();
    let grant = match resolution {
        ApprovalResolution::Approved(grant) => *grant,
        other => panic!("expected Approved, got {other:?}"),
    };
    assert_eq!(grant.kind, GrantKind::Once);
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let permit = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", grant.grant_id.as_str(), "op-gate",
        h.lease.fencing_token.0, rev,
    )).await.unwrap();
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
    h.store.commit(commit_request(
        "turn-1", "run-1", "op-term", h.lease.fencing_token.0, rev,
        vec![new_fact("fact-term", DurableFact::RunTerminal { terminal: RunTerminal::Completed })],
    )).await.unwrap();
    let rev2 = revision(h.store.as_ref(), "turn-1", "run-1").await;
    h.store.admit(admit_request("turn-1", "run-2", "op-admit-2", Some(rev2))).await.unwrap();
    let error = h.adapter.resolve(resolve_request(&approval.approval_id, "op-late")).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::StaleRun);
});

sdv_policy!(revoked_grant_cannot_be_revived, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter.record_decision(&approval.approval_id, ApprovalState::Approved, "idem-a").await.unwrap();
    h.adapter.revoke(&approval.approval_id, "idem-r").await.unwrap();
    let resolution = h.adapter.resolve(resolve_request(&approval.approval_id, "op-r")).await.unwrap();
    assert!(matches!(resolution, ApprovalResolution::Revoked));
    let error = h.adapter.record_decision(&approval.approval_id, ApprovalState::Approved, "idem-late").await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ApprovalDenied);
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let gate_error = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", "grant-x", "op-gate", h.lease.fencing_token.0, rev,
    )).await.unwrap_err();
    assert!(matches!(gate_error.code, KernelErrorCode::CallNotApproved | KernelErrorCode::GrantRevoked | KernelErrorCode::GrantNotFound));
});

sdv_policy!(expired_approval_cannot_be_revived, store, {
    let ledger = Arc::new(MemoryApprovalLedger::new());
    ledger.create(&ApprovalRecord {
        approval_id: ApprovalId::new("approval-expired"),
        request: decision_request("turn-1", "run-1", "call-1"),
        expires_at: 0,
        requested_at: ts(),
        state: ApprovalState::Pending,
        idempotency_key: None,
        decision_digest: None,
    }).unwrap();
    let h = harness_with_ledger(store, RiskLevel::High, ledger).await;
    let resolution = h.adapter.resolve(resolve_request(&ApprovalId::new("approval-expired"), "op-e")).await.unwrap();
    assert!(matches!(resolution, ApprovalResolution::Expired));
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let gate_error = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", "grant-x", "op-gate", h.lease.fencing_token.0, rev,
    )).await.unwrap_err();
    assert!(matches!(gate_error.code, KernelErrorCode::CallNotApproved | KernelErrorCode::GrantExpired | KernelErrorCode::GrantNotFound));
});

sdv_policy!(consumed_grant_cannot_open_second_gate, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter.record_decision(&approval.approval_id, ApprovalState::Approved, "idem-a").await.unwrap();
    let grant = match h.adapter.resolve(resolve_request(&approval.approval_id, "op-r")).await.unwrap() {
        ApprovalResolution::Approved(grant) => *grant,
        other => panic!("expected Approved, got {other:?}"),
    };
    let rev = revision(h.store.as_ref(), "turn-1", "run-1").await;
    h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", grant.grant_id.as_str(), "op-gate", h.lease.fencing_token.0, rev,
    )).await.unwrap();
    let again = h.adapter.resolve(resolve_request(&approval.approval_id, "op-r2")).await.unwrap();
    assert!(matches!(again, ApprovalResolution::Approved(_)));
    let rev2 = revision(h.store.as_ref(), "turn-1", "run-1").await;
    let error = h.store.open_execution_gate(gate_request(
        "turn-1", "run-1", "call-1", grant.grant_id.as_str(), "op-gate-2", h.lease.fencing_token.0, rev2,
    )).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::GrantConsumed);
});

sdv_policy!(denied_approval_is_terminal, store, {
    let h = harness(store, RiskLevel::High).await;
    let approval = need_approval(&h).await;
    h.adapter.record_decision(&approval.approval_id, ApprovalState::Denied, "idem-d").await.unwrap();
    let resolution = h.adapter.resolve(resolve_request(&approval.approval_id, "op-d")).await.unwrap();
    assert!(matches!(resolution, ApprovalResolution::Denied));
    let error = h.adapter.record_decision(&approval.approval_id, ApprovalState::Approved, "idem-late").await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ApprovalDenied);
});

sdv_policy!(resolve_unknown_approval_fails_closed, store, {
    let h = harness(store, RiskLevel::High).await;
    let error = h.adapter.resolve(resolve_request(&ApprovalId::new("missing"), "op-x")).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ApprovalUnavailable);
});

sdv_policy!(unregistered_permission_denies, store, {
    let gateway = empty_gateway();
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store.clone();
    let adapter = adapter_with(gateway, Arc::new(MemoryApprovalLedger::new()), writer, RiskLevel::Low);
    let lease = prepared(store.as_ref()).await;
    let decision = adapter.decide(decision_request("turn-1", "run-1", "call-1")).await.unwrap();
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
    let error = adapter.decide(decision_request("turn-1", "run-1", "call-1")).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::PolicyUnavailable);
}