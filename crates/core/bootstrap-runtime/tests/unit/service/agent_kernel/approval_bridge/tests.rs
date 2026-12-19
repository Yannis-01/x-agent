//! Approval access is checked against durable subject binding before any replay or write.
use crate::service::builtin_runtime::BuiltinRuntime;
use agent_runtime_contracts::agent_kernel::PolicyDecisionRequest;
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    ApprovalLedger, ApprovalRecord, ApprovalState, SqliteApprovalLedger,
};
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::permission_approval::config::{
    KernelApprovalBridge, KernelApprovalPrincipal,
};
use core_bootstrap_agent_kernel::approval_bridge::{ApprovalBridge, permitted};
use core_contracts::{
    ApprovalId, TurnId,
    agent_kernel::{CallId, Digest, DigestAlgorithm, RunId, SubjectRef, Timestamp},
};
use std::sync::Arc;

fn test_digest(value: &str) -> Digest {
    Digest::new(
        DigestAlgorithm::Sha256,
        codeagent_plugin_agent_kernel::digest::sha256_hex(value.as_bytes()),
    )
    .unwrap()
}

/// UT for rejected cross-subject answers after reopening a persisted approval.
/// # Brief
/// Seed approval truth, reconstruct its public bridge and attempt both approval and rejection.
#[tokio::test]
async fn ut_reopened_approval_rejects_another_subject_without_mutation() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("db")).unwrap();
    let path = directory.path().join("db/agent-kernel-approvals.sqlite");
    let id = ApprovalId::new("approval-owner-test");
    {
        let ledger = SqliteApprovalLedger::open(&path).unwrap();
        ledger
            .create(&ApprovalRecord {
                session_id: Some("conversation-owner".into()),
                tool_name: Some("test-tool".into()),
                approval_id: id.clone(),
                request: PolicyDecisionRequest {
                    turn_id: TurnId::new("turn-owner"),
                    run_id: RunId::new("run-owner"),
                    call_id: CallId::new("call-owner"),
                    subject: SubjectRef {
                        subject_kind: "user".into(),
                        subject_id: "alice".into(),
                    },
                    subject_digest: test_digest("alice"),
                    final_args: serde_json::json!({}),
                    args_digest: test_digest("args"),
                    tool_binding_digest: test_digest("tool"),
                    policy_generation: 1,
                    permission_boundary_digest: test_digest("boundary"),
                },
                expires_at: 9_223_372_036_854_775_807,
                requested_at: Timestamp("2026-12-14T00:00:00.000Z".into()),
                state: ApprovalState::Pending,
                idempotency_key: None,
                decision_digest: None,
                denial_message: None,
            })
            .unwrap();
    }
    let runtime = BuiltinRuntime::new();
    let bridge = ApprovalBridge {
        data_dir: directory.path().to_path_buf(),
        context: runtime.context(),
        gateway: Arc::new(std::sync::Mutex::new(Default::default())),
    };
    let caller = KernelApprovalPrincipal::User("bob".into());
    assert!(bridge.pending(caller.clone()).await.unwrap().is_empty());
    for reply in [ReplyChoice::Once, ReplyChoice::Reject] {
        let result = bridge
            .reply(
                caller.clone(),
                ReplyPermission {
                    request_id: id.as_str().into(),
                    reply: Some(reply),
                    message: None,
                },
            )
            .await;
        assert_eq!(result, Err(ApprovalError::NotFound));
    }
    let ledger = SqliteApprovalLedger::open(&path).unwrap();
    let unchanged = ledger.load(&id).unwrap().unwrap();
    assert_eq!(unchanged.state, ApprovalState::Pending);
    assert_eq!(unchanged.idempotency_key, None);
    assert_eq!(unchanged.decision_digest, None);
}

/// UT for exact subject-kind matching and explicit local-operator authority.
/// # Brief
/// A matching textual ID from another subject kind must not grant access.
#[test]
fn ut_approval_access_preserves_subject_namespace() {
    let caller = KernelApprovalPrincipal::User("alice".into());
    let user = SubjectRef {
        subject_kind: "user".into(),
        subject_id: "alice".into(),
    };
    let service = SubjectRef {
        subject_kind: "service".into(),
        subject_id: "alice".into(),
    };
    assert!(permitted(&caller, &user));
    assert!(!permitted(&caller, &service));
    assert!(permitted(&KernelApprovalPrincipal::LocalOperator, &service));
}
