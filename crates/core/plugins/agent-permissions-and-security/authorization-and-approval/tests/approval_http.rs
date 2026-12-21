//! 通过真实 HTTP 路由验证运行时审批接口的身份边界与持久回执。

use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    LinkedApprovalState, NewApprovalRequest, PendingRuntimeApproval, PolicyEvaluationAudit,
    ReadyApproval, RuntimeApprovalActor, RuntimeApprovalBinding, RuntimeApprovalDecision,
    RuntimeApprovalStore, RuntimeApprovalStoreError, StoredApprovalCheckpoint,
    VerifyRenewalCandidate,
};
use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::Response,
};
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityGateway, PolicyPlugin};
use codeagent_plugin_authorization_and_approval::plugin::approval::RuntimeApprovalPlugin;
use codeagent_plugin_http_server::HttpServerPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Runtime, ServiceVisibility};
use core_contracts::DurableTurnTransition;
use core_runtime_services::http_server::{DeviceIdentity, HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    router: Router,
    store: Arc<MemoryStore>,
}

#[derive(Default)]
struct MemoryStore {
    approvals: Mutex<HashMap<String, StoredApproval>>,
}

struct StoredApproval {
    binding: RuntimeApprovalBinding,
    expires_at: u64,
    state: &'static str,
    idempotency_key: Option<String>,
    decision_digest: Option<String>,
    actor: Option<String>,
}

impl RuntimeApprovalStore for MemoryStore {
    fn audit_policy_evaluation(
        &self,
        _audit: PolicyEvaluationAudit<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        Ok(())
    }

    fn create_legacy_approval(
        &self,
        approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        let binding = RuntimeApprovalBinding {
            approval_id: approval.binding.approval_id.to_owned(),
            subject_id: approval.binding.subject_id.to_owned(),
            session_id: approval.binding.session_id.to_owned(),
            turn_id: approval.binding.turn_id.to_owned(),
            binding_digest: approval.binding.binding_digest.to_owned(),
        };
        self.approvals.lock().unwrap().insert(
            binding.approval_id.clone(),
            StoredApproval {
                binding,
                expires_at: approval.expires_at,
                state: "Pending",
                idempotency_key: None,
                decision_digest: None,
                actor: None,
            },
        );
        Ok(())
    }

    fn verify_legacy_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        now: u64,
        affirming: bool,
    ) -> Result<(), RuntimeApprovalStoreError> {
        let approvals = self.approvals.lock().unwrap();
        let stored = approvals
            .get(binding.approval_id)
            .ok_or(RuntimeApprovalStoreError::NotFound)?;
        if stored.binding.as_record().approval_id != binding.approval_id
            || stored.binding.subject_id != binding.subject_id
            || stored.binding.session_id != binding.session_id
            || stored.binding.turn_id != binding.turn_id
            || stored.binding.binding_digest != binding.binding_digest
            || now >= stored.expires_at
            || (affirming && stored.state != "Approved")
        {
            return Err(RuntimeApprovalStoreError::StateConflict);
        }
        Ok(())
    }

    fn pending(
        &self,
        _session_id: &str,
        _subject_id: &str,
    ) -> Result<Option<PendingRuntimeApproval>, RuntimeApprovalStoreError> {
        Ok(None)
    }

    fn binding(
        &self,
        approval_id: &str,
    ) -> Result<Option<RuntimeApprovalBinding>, RuntimeApprovalStoreError> {
        Ok(self
            .approvals
            .lock()
            .unwrap()
            .get(approval_id)
            .map(|stored| stored.binding.clone()))
    }

    fn replay_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
    ) -> Result<bool, RuntimeApprovalStoreError> {
        let approvals = self.approvals.lock().unwrap();
        let Some(stored) = approvals.get(&command.binding.approval_id) else {
            return Ok(false);
        };
        Ok(
            stored.idempotency_key.as_deref() == Some(command.idempotency_key)
                && stored.decision_digest.as_deref() == Some(command.decision_digest),
        )
    }

    fn commit_decision(
        &self,
        command: RuntimeApprovalDecision<'_>,
        _actor: RuntimeApprovalActor<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        let mut approvals = self.approvals.lock().unwrap();
        let stored = approvals
            .get_mut(&command.binding.approval_id)
            .ok_or(RuntimeApprovalStoreError::NotFound)?;
        if stored.state != "Pending" {
            return Err(RuntimeApprovalStoreError::StateConflict);
        }
        stored.state = match command.decision {
            authorization_and_approval_contracts::RuntimeApprovalDecisionKind::Approved => {
                "Approved"
            }
            authorization_and_approval_contracts::RuntimeApprovalDecisionKind::Denied
            | authorization_and_approval_contracts::RuntimeApprovalDecisionKind::Cancelled => {
                "Denied"
            }
        };
        stored.idempotency_key = Some(command.idempotency_key.to_owned());
        stored.decision_digest = Some(command.decision_digest.to_owned());
        stored.actor = match _actor {
            RuntimeApprovalActor::Trusted => None,
            RuntimeApprovalActor::OwnerDevice(device) => Some(device.to_owned()),
        };
        Ok(())
    }

    fn checkpoint(
        &self,
        _turn_id: &str,
        _waiting_version: i64,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        Ok(None)
    }

    fn commit_waiting(
        &self,
        _change: DurableTurnTransition<'_>,
        _model_step: u32,
        _sealed_json: &str,
        _approval: Option<NewApprovalRequest<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        unimplemented!()
    }

    fn consume_checkpoint(
        &self,
        _change: DurableTurnTransition<'_>,
        _checkpoint: &StoredApprovalCheckpoint,
        _approval: Option<(ApprovalBindingRecord<'_>, u64)>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        unimplemented!()
    }

    fn close_checkpoint(
        &self,
        _change: DurableTurnTransition<'_>,
        _checkpoint: &StoredApprovalCheckpoint,
        _binding: ApprovalBindingRecord<'_>,
        _disposition: LinkedApprovalState,
        _promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        unimplemented!()
    }

    fn replay_renewal(
        &self,
        _command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<ApprovalRenewalReceipt>, RuntimeApprovalStoreError> {
        Ok(None)
    }

    fn renewable_checkpoint(
        &self,
        _command: &ApprovalRenewalCommand<'_>,
    ) -> Result<Option<StoredApprovalCheckpoint>, RuntimeApprovalStoreError> {
        Ok(None)
    }

    fn renew_checkpoint(
        &self,
        _command: &ApprovalRenewalCommand<'_>,
        _change: DurableTurnTransition<'_>,
        _previous: &StoredApprovalCheckpoint,
        _sealed_json: &str,
        _approval: NewApprovalRequest<'_>,
    ) -> Result<(), RuntimeApprovalStoreError> {
        unimplemented!()
    }

    fn after_checkpoint_transition(
        &self,
        _session_id: &str,
        _snapshot_id: &str,
        _schema: &str,
    ) -> Result<(), RuntimeApprovalStoreError> {
        Ok(())
    }

    fn read_ready(&self) -> Result<Vec<ReadyApproval>, RuntimeApprovalStoreError> {
        Ok(Vec::new())
    }

    fn suspend_checkpoint(
        &self,
        _change: DurableTurnTransition<'_>,
        _checkpoint: &StoredApprovalCheckpoint,
    ) -> Result<(), RuntimeApprovalStoreError> {
        unimplemented!()
    }

    fn renewal_candidates(
        &self,
        _after: Option<&str>,
        _verify: &mut VerifyRenewalCandidate<'_>,
    ) -> Result<ApprovalRenewalPage, RuntimeApprovalStoreError> {
        unimplemented!()
    }
}

impl MemoryStore {
    fn seed_runtime(&self, approval_id: &str, subject_id: &str) {
        self.approvals.lock().unwrap().insert(
            approval_id.to_owned(),
            StoredApproval {
                binding: RuntimeApprovalBinding {
                    approval_id: approval_id.to_owned(),
                    subject_id: subject_id.to_owned(),
                    session_id: "session".to_owned(),
                    turn_id: "turn".to_owned(),
                    binding_digest: "digest".to_owned(),
                },
                expires_at: u64::MAX,
                state: "Pending",
                idempotency_key: None,
                decision_digest: None,
                actor: None,
            },
        );
    }

    fn actor(&self, approval_id: &str) -> Option<String> {
        self.approvals
            .lock()
            .unwrap()
            .get(approval_id)
            .and_then(|stored| stored.actor.clone())
    }
}

async fn start() -> Fixture {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");

    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    gateway
        .lock()
        .unwrap()
        .register_permissions("plugin.text", ["text.transform".to_owned()]);
    context
        .plugin(PolicyPlugin::default(), gateway)
        .await
        .expect("policy plugin")
        .ready()
        .await
        .expect("policy ready");

    let store = Arc::new(MemoryStore::default());
    context
        .plugin(
            RuntimeApprovalPlugin,
            store.clone() as Arc<dyn RuntimeApprovalStore>,
        )
        .await
        .expect("runtime approval plugin")
        .ready()
        .await
        .expect("runtime approval ready");

    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Fixture {
        _runtime: runtime,
        router,
        store,
    }
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    principal: Option<RequestPrincipal>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let mut request = builder.body(body).expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

async fn request_with_device(
    router: &Router,
    path: &str,
    owner_id: &str,
    device_id: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("valid request");
    request.extensions_mut().insert(RequestPrincipal::Device {
        owner_id: owner_id.to_owned(),
    });
    if let Some(device_id) = device_id {
        request.extensions_mut().insert(DeviceIdentity {
            owner_id: owner_id.to_owned(),
            device_id: device_id.to_owned(),
        });
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

fn capability() -> Value {
    json!({
        "request_id": "evaluate",
        "subject_id": "local-user",
        "session_id": "session",
        "turn_id": "turn",
        "plugin_id": "plugin.text",
        "plugin_version": "1.0.0",
        "capability": "text.transform",
        "action": "uppercase",
        "parameter_digest": "digest",
        "permissions": ["text.transform"],
        "risk": "high",
        "policy_version": "test-policy",
    })
}

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

#[tokio::test]
async fn approval_routes_require_an_authenticated_identity() {
    let fixture = start().await;
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/capabilities/evaluate",
        None,
        Some(capability()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");

    let mut decision = capability();
    decision["decision"] = json!("approved");
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/approvals/missing/respond",
        None,
        Some(decision),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn launcher_and_device_keep_the_legacy_approval_boundary() {
    let fixture = start().await;
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/capabilities/evaluate",
        Some(RequestPrincipal::Launcher),
        Some(capability()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["decision"], "require_approval");
    let approval = body["approval_id"].as_str().unwrap().to_owned();
    let respond = format!("/api/v1/approvals/{approval}/respond");
    let authorize = format!("/api/v1/approvals/{approval}/authorize");

    let mut decision = capability();
    decision["request_id"] = json!("respond");
    decision["idempotency_key"] = json!("respond-key");
    decision["decision"] = json!("approved");
    decision["turn_state_version"] = json!(1);
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        &respond,
        Some(device()),
        Some(decision.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["error_code"], "permission_denied");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        &respond,
        Some(RequestPrincipal::Launcher),
        Some(decision.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "resolved");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        &authorize,
        Some(RequestPrincipal::Launcher),
        Some(capability()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["decision"], "allow");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        &authorize,
        Some(device()),
        Some(capability()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["error_code"], "permission_denied");
}

#[tokio::test]
async fn runtime_response_keeps_owner_and_operator_semantics() {
    let fixture = start().await;
    let approval = "approval-turn-00000000000000000000000000000001";
    let path = format!("/api/v1/approvals/{approval}/respond");
    let decision = json!({
        "request_id": "respond",
        "idempotency_key": "respond-key",
        "approval_id": approval,
        "turn_state_version": 1,
        "decision": "approved",
    });
    fixture.store.seed_runtime(approval, "local-user");

    // 具备写作用域的设备令牌由宿主写入设备身份，提交时记录实际操作设备。
    let (status, body) = request_with_device(
        &fixture.router,
        &path,
        "local-user",
        Some("ordinary"),
        decision.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(fixture.store.actor(approval).as_deref(), Some("ordinary"));

    // 审批专用操作员令牌不携带设备身份，按可信操作者提交，不写设备审计。
    let operator = "approval-turn-00000000000000000000000000000002";
    fixture.store.seed_runtime(operator, "local-user");
    let operator_path = format!("/api/v1/approvals/{operator}/respond");
    let mut operator_decision = decision.clone();
    operator_decision["approval_id"] = json!(operator);
    let (status, body) = request_with_device(
        &fixture.router,
        &operator_path,
        "local-user",
        None,
        operator_decision,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(fixture.store.actor(operator), None);

    // 归属校验：其他主体的设备身份不能决定这条审批。
    let foreign = "approval-turn-00000000000000000000000000000003";
    fixture.store.seed_runtime(foreign, "local-user");
    let foreign_path = format!("/api/v1/approvals/{foreign}/respond");
    let mut foreign_decision = decision.clone();
    foreign_decision["approval_id"] = json!(foreign);
    let (status, body) = request_with_device(
        &fixture.router,
        &foreign_path,
        "another-user",
        Some("foreign"),
        foreign_decision,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        &path,
        None,
        Some(decision.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}
