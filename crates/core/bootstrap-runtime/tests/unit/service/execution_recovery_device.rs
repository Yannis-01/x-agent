//! Device admission and revocation checks that need the runtime credential host.

use crate::device_credentials::{TokenScope, token_digest};
use crate::service::execution_recovery::Journal;
use agent_runtime_contracts::AgentRecoveryApi;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RecoveryKey as Key, RecoveryOperation as Op, RecoveryPhase as Phase,
    RecoveryReceipt, RunAgentRequest, SubmissionId, ToolEvidence,
};
use agent_runtime_contracts::services::execution_and_scheduling::RecoveryError as Error;
use core_bootstrap_recovery::journal::{DeviceAdmission, with_device_admission};
use core_contracts::SessionId;
use std::time::Duration;

fn request(id: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        SessionId::new(id),
        Prompt::text("private user input"),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

fn queue(j: &Journal, session: &str, sub: &str, workspace: &str) -> Key {
    j.admit(
        &request(session),
        &SubmissionId::new(sub),
        Some(workspace),
        true,
        None,
    )
    .unwrap()
}

fn checkpoint(j: &Journal, k: &Key, phase: Phase) -> Result<RecoveryReceipt, Error> {
    j.apply(Op::Checkpoint {
        key: k.clone(),
        phase,
        run_id: Some("run".into()),
    })
}

fn tool(j: &Journal, k: &Key, evidence: ToolEvidence) -> Result<RecoveryReceipt, Error> {
    j.apply(Op::Reconcile {
        key: k.clone(),
        run_id: "run".into(),
        call_id: "call".into(),
        evidence,
    })
}

#[tokio::test]
async fn device_recovery_does_not_gain_launcher_authority_or_survive_revocation() {
    use codeagent_plugin_session_management::storage::SqliteStore;

    for revoke_device in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory().unwrap();
        let devices =
            codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
        devices
            .register_device("fixture", "local-user", "keychain:fixture")
            .unwrap();
        let token = devices
            .issue_token("fixture", &[TokenScope::Write], Duration::from_secs(120))
            .unwrap();
        let grant = DeviceAdmission {
            owner: "local-user".to_owned(),
            digest: token_digest(token.expose_secret()),
        };
        let old = Journal::open(dir.path())
            .unwrap()
            .with_device_store(store.clone());
        let k = with_device_admission(Some(grant.clone()), async {
            queue(&old, "device", "input", "ws")
        })
        .await;
        let fresh = Journal::open(dir.path()).unwrap().with_device_store(store);
        let ticket = fresh.apply(Op::Claim { key: k }).unwrap().key;
        let req = fresh.request(&ticket).unwrap();
        let accept = || fresh.admit(&req, &ticket.submission_id, Some("ws"), true, Some(&ticket));
        assert_eq!(accept(), Err(Error::UnsafeResume));
        let mismatched = DeviceAdmission {
            owner: "other".to_owned(),
            ..grant.clone()
        };
        assert_eq!(
            with_device_admission(Some(mismatched), async { accept() }).await,
            Err(Error::UnsafeResume)
        );
        with_device_admission(Some(grant), async { accept() })
            .await
            .unwrap();
        checkpoint(&fresh, &ticket, Phase::Running).unwrap();
        tool(&fresh, &ticket, ToolEvidence::Started).unwrap();
        assert!(fresh.admit_effect("device", "run", "call-1", "Read", &serde_json::json!({})));
        assert!(!fresh.admit_effect("device", "stale", "call-2", "Read", &serde_json::json!({})));
        if revoke_device {
            assert!(devices.revoke_device("fixture").unwrap());
        } else {
            assert!(devices.revoke_token(&token.token_id).unwrap());
        }
        assert!(!fresh.admit_effect("device", "run", "call-3", "Read", &serde_json::json!({})));
        tool(&fresh, &ticket, ToolEvidence::NotExecuted).unwrap();
        let retry = fresh.apply(Op::Reconcile {
            key: ticket.clone(),
            run_id: "run".into(),
            call_id: "other".into(),
            evidence: ToolEvidence::Started,
        });
        assert_eq!(retry, Err(Error::UnsafeResume));
    }
}
