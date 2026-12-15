//! 真实路由及 WebSocket 决定入口使用同一已装配代次。

use super::{RuntimeApprovalPlugin, RuntimeApprovalService};
use crate::{ServerState, approval::linked_decision, router};
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    LinkedApprovalState, NewApprovalRequest, PendingRuntimeApproval, PolicyEvaluationAudit,
    ReadyApproval, RuntimeApprovalActor, RuntimeApprovalBinding, RuntimeApprovalDecision,
    RuntimeApprovalStore, RuntimeApprovalStoreError, StoredApprovalCheckpoint,
    VerifyRenewalCandidate,
};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header::AUTHORIZATION},
    response::Response,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::{FiberHandle, PreparedPlugin, Runtime};
use core_contracts::DurableTurnTransition;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tower::ServiceExt;

#[path = "tests/legacy.rs"]
mod legacy;

const ID: &str = "approval-turn-00000000000000000000000000000001";
const SESSION: &str = "session-from-bound-store";
const TOKEN: &str = "trusted-approval";

#[tokio::test]
async fn runtime_approval_queries_and_decisions_use_the_mounted_store() {
    let (_runtime, _fiber, state, store) = fixture().await;
    let pending = get(&state).await;
    assert_eq!(pending.status(), StatusCode::OK);
    assert_eq!(
        pending.headers()[axum::http::header::CACHE_CONTROL],
        "no-store"
    );
    let body = json_body(pending).await;
    assert_eq!(body["approval_id"], ID);
    assert_eq!(body["session_id"], SESSION);

    let result = post(&state).await;
    assert_eq!(result.status(), StatusCode::ACCEPTED);
    assert_eq!(
        json_body(result).await,
        json!({"approval_id": ID, "state": "resolved"})
    );

    let request = serde_json::from_value(decision()).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer trusted-approval"),
    );
    let result = linked_decision::execute(&state, &headers, &request, None, Some(SESSION), false);
    assert_eq!(result.status(), StatusCode::ACCEPTED);
    assert_eq!(
        *store.calls.lock().unwrap(),
        [
            "pending", "binding", "replay", "commit", "binding", "replay"
        ]
    );
}

#[tokio::test]
async fn pending_approval_rejects_missing_credentials_before_reading_the_store() {
    let (_runtime, _fiber, state, store) = fixture().await;
    let response = router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/sessions/{SESSION}/approval"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json_body(response).await["retryable"], false);
    assert!(store.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retired_approval_store_rejects_queries_and_decisions_without_sqlite_fallback() {
    let (_runtime, fiber, state, store) = fixture().await;
    fiber.dispose().await.unwrap();
    for result in [get(&state).await, post(&state).await] {
        assert_eq!(result.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json_body(result).await["retryable"], true);
    }
    assert!(store.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn checkpoint_reads_remain_bound_to_the_mounted_approval_generation() {
    let (_runtime, fiber, state, store) = fixture().await;
    let selected = state.runtime_approval().unwrap();
    let checkpoint = selected.checkpoint("turn", 7).unwrap().unwrap();
    assert_eq!(checkpoint.sealed_json, "sealed-by-selected-backend");
    fiber.dispose().await.unwrap();
    assert!(matches!(
        selected.checkpoint("turn", 7),
        Err(RuntimeApprovalStoreError::Unavailable)
    ));
    assert_eq!(*store.calls.lock().unwrap(), ["checkpoint"]);
}

async fn fixture() -> (Runtime, FiberHandle, ServerState, Arc<ProbeStore>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let store = Arc::new(ProbeStore::default());
    let prepared = PreparedPlugin::prepare(RuntimeApprovalPlugin, store.clone()).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();
    // 真实但空的 SQLite 确保错误回退不会被误判为已选代次的行为。
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.auth_token = Some(TOKEN.into());
    state.bind_runtime_approval(
        context
            .get::<RuntimeApprovalService>()
            .unwrap()
            .trace(context.clone())
            .original()
            .clone(),
    );
    (runtime, fiber, state, store)
}

fn decision() -> Value {
    json!({
        "request_id": "request",
        "idempotency_key": "idem",
        "approval_id": ID,
        "turn_state_version": 7,
        "decision": "approved"
    })
}

async fn get(state: &ServerState) -> Response {
    request(
        state,
        "GET",
        format!("/api/v1/sessions/{SESSION}/approval"),
        Body::empty(),
    )
    .await
}

async fn post(state: &ServerState) -> Response {
    request(
        state,
        "POST",
        format!("/api/v1/approvals/{ID}/respond"),
        Body::from(decision().to_string()),
    )
    .await
}

async fn request(state: &ServerState, method: &str, path: String, body: Body) -> Response {
    router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}

#[derive(Default)]
struct ProbeStore {
    calls: Mutex<Vec<&'static str>>,
    resolved: AtomicBool,
    reject_legacy_creation: AtomicBool,
    last_legacy_approval: Mutex<Option<String>>,
}

impl RuntimeApprovalStore for ProbeStore {
    fn audit_policy_evaluation(
        &self,
        audit: PolicyEvaluationAudit<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        assert_eq!(audit.session_id, SESSION);
        assert_eq!(audit.subject_id, "local-user");
        assert_eq!(audit.trace_id, audit.request_id);
        assert_eq!(audit.resource_digest.len(), 64);
        assert_eq!(audit.binding_digest.len(), 64);
        self.calls.lock().unwrap().push(match audit.decision {
            authorization_and_approval_contracts::AutomaticPolicyDecision::Allow => "audit-allow",
            authorization_and_approval_contracts::AutomaticPolicyDecision::Deny => "audit-deny",
        });
        Ok(())
    }

    fn create_legacy_approval(
        &self,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        assert!(approval.binding.approval_id.starts_with("approval-http-"));
        assert_eq!(approval.binding.session_id, SESSION);
        assert_eq!(approval.binding.subject_id, "local-user");
        assert_eq!(approval.risk, "high");
        assert!(approval.overview.is_none());
        self.calls.lock().unwrap().push("create-legacy");
        *self.last_legacy_approval.lock().unwrap() = Some(approval.binding.approval_id.to_owned());
        if self.reject_legacy_creation.load(Ordering::Relaxed) {
            return Err(RuntimeApprovalStoreError::WriteContention);
        }
        Ok(())
    }

    fn verify_legacy_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        _now: u64,
        affirming: bool,
    ) -> Result<(), RuntimeApprovalStoreError> {
        assert!(binding.approval_id.starts_with("approval-http-"));
        assert_eq!(binding.session_id, SESSION);
        assert_eq!(binding.subject_id, "local-user");
        assert_eq!(affirming, self.resolved.load(Ordering::Relaxed));
        self.calls.lock().unwrap().push(if affirming {
            "verify-approved"
        } else {
            "verify-pending"
        });
        Ok(())
    }

    fn pending(
        &self,
        session_id: &str,
        subject_id: &str,
    ) -> Result<Option<PendingRuntimeApproval>, RuntimeApprovalStoreError> {
        assert_eq!((session_id, subject_id), (SESSION, "local-user"));
        self.calls.lock().unwrap().push("pending");
        Ok(Some(PendingRuntimeApproval {
            approval_id: ID.into(),
            session_id: SESSION.into(),
            turn_id: "turn".into(),
            turn_state_version: 7,
            expires_at: 999_999_999,
            plugin_id: "plugin".into(),
            plugin_version: "1.0.0".into(),
            capability: "tool".into(),
            action: "write".into(),
            risk: "high".into(),
            permissions: vec!["artifact:write".into()],
            parameter_digest: "a".repeat(64),
        }))
    }

    fn binding(
        &self,
        approval_id: &str,
    ) -> Result<Option<RuntimeApprovalBinding>, RuntimeApprovalStoreError> {
        assert_eq!(approval_id, ID);
        self.calls.lock().unwrap().push("binding");
        Ok(Some(RuntimeApprovalBinding {
            approval_id: ID.into(),
            subject_id: "local-user".into(),
            session_id: SESSION.into(),
            turn_id: "turn".into(),
            binding_digest: "b".repeat(64),
        }))
    }

    fn replay_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
    ) -> Result<bool, RuntimeApprovalStoreError> {
        assert_eq!(command.idempotency_key, "idem");
        self.calls.lock().unwrap().push("replay");
        Ok(self.resolved.load(Ordering::Relaxed))
    }

    fn commit_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
        actor: RuntimeApprovalActor<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        assert_eq!(actor, RuntimeApprovalActor::Trusted);
        assert_eq!(command.decision.as_str(), "approved");
        assert_eq!(command.turn_state_version, 7);
        assert_eq!(command.binding.session_id, SESSION);
        self.calls.lock().unwrap().push("commit");
        self.resolved.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn checkpoint(
        &self,
        turn_id: &str,
        waiting_version: i64,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        self.calls.lock().unwrap().push("checkpoint");
        Ok(Some(StoredApprovalCheckpoint {
            checkpoint_id: "checkpoint".into(),
            turn_id: turn_id.into(),
            session_id: SESSION.into(),
            workspace_id: "workspace".into(),
            owner_id: "local-user".into(),
            waiting_version,
            sealed_json: "sealed-by-selected-backend".into(),
        }))
    }

    fn commit_waiting(
        &self,
        _change: DurableTurnTransition<'_>,
        _model_step: u32,
        _sealed_json: &str,
        _approval: Option<NewApprovalRequest<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn consume_checkpoint(
        &self,
        _change: DurableTurnTransition<'_>,
        _checkpoint: &StoredApprovalCheckpoint,
        _approval: Option<(ApprovalBindingRecord<'_>, u64)>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn close_checkpoint(
        &self,
        _change: DurableTurnTransition<'_>,
        _checkpoint: &StoredApprovalCheckpoint,
        _binding: ApprovalBindingRecord<'_>,
        _disposition: LinkedApprovalState,
        _promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn replay_renewal(
        &self,
        _command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<ApprovalRenewalReceipt>, RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn renewable_checkpoint(
        &self,
        _command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn renew_checkpoint(
        &self,
        _command: &ApprovalRenewalCommand<'_>,
        _change: DurableTurnTransition<'_>,
        _previous: &StoredApprovalCheckpoint,
        _sealed_json: &str,
        _approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn after_checkpoint_transition(
        &self,
        _session_id: &str,
        _snapshot_id: &str,
        _schema: &str,
    ) -> Result<(), RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn read_ready(&self) -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn suspend_checkpoint(
        &self,
        _change: DurableTurnTransition<'_>,
        _checkpoint: &StoredApprovalCheckpoint,
    ) -> Result<(), RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }

    fn renewal_candidates(
        &self,
        _after: Option<&str>,
        _verify: &mut VerifyRenewalCandidate<'_>,
    ) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError> {
        panic!("unexpected checkpoint operation")
    }
}
