use super::*;
use axum::body::{Body, to_bytes};
use codeagent_plugin_session_management::storage::SqliteStore;
use http::{Request, StatusCode};
use tower::ServiceExt;

/// 创建一个空的 Cordis 代次并捕获其上下文，供需要 Controller 的单测使用。
///
/// 返回的宿主必须与测试同寿命：Controller 的代次清理登记在该上下文上。
pub(crate) async fn detached_agent_context() -> (cordis_rs::Runtime, cordis_rs::PluginRunContext) {
    let host = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let captured = std::sync::Arc::new(std::sync::OnceLock::new());
    let cell = std::sync::Arc::clone(&captured);
    host.context()
        .inject(
            "detached-agent-controller-context",
            cordis_rs::InjectSpec::none(),
            move |ctx: cordis_rs::PluginRunContext| {
                let cell = std::sync::Arc::clone(&cell);
                async move {
                    let _ = cell.set(ctx);
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .expect("detached context must activate");
    let ctx = captured.get().expect("context captured").clone();
    (host, ctx)
}

#[path = "tests/approval_clock.rs"]
mod approval_clock;
#[path = "tests/session_projection.rs"]
mod session_projection;
#[path = "tests/subscriptions.rs"]
mod subscriptions;
#[path = "tests/write_json.rs"]
mod write_json;

#[path = "tests/admission.rs"]
mod admission;

#[path = "session_controller/tests.rs"]
mod session_controller;

#[path = "../../../../../apps/server/tests/support/wasi_component.rs"]
pub(crate) mod wasi_component;

#[path = "../support/sse_bus.rs"]
pub(crate) mod sse_bus_support;

/// 为同步构造的测试状态提供一个进程寿命的 V2 Controller。
///
/// `ServerState` 的构造是同步的，无法持有异步创建的 Cordis 宿主；测试进程内泄漏
/// 宿主可保证 Controller 的代次在用例期间始终打开。
pub(crate) async fn default_test_agent_controller()
-> std::sync::Arc<codeagent_plugin_agent_runtime::AgentRuntimeController> {
    let (host, ctx) = detached_agent_context().await;
    std::mem::forget(host);
    let service = codeagent_plugin_agent_runtime::AgentRuntimeService::with_delegates(
        ctx.clone(),
        agent_runtime_contracts::execution_and_scheduling::RuntimeConfig::default(),
        codeagent_plugin_agent_runtime::DefaultLoopFactory::default(),
        codeagent_plugin_agent_runtime::InMemorySessionDelegate::default(),
    )
    .expect("valid test agent service");
    std::sync::Arc::new(
        codeagent_plugin_agent_runtime::AgentRuntimeController::with_service(
            ctx,
            std::sync::Arc::new(service),
        )
        .expect("valid test agent controller"),
    )
}

/// 创建当前本机用户的默认 Session 和首个分支。
fn persist_session(
    store: &SqliteStore,
    session_id: &str,
) -> Result<(), codeagent_plugin_session_management::storage::StorageError> {
    store.create_legacy_local_session(session_id)
}

#[tokio::test]
async fn health_endpoint_is_available_without_authentication() {
    let response = router(ServerState::with_auth_token("secret"))
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn writes_require_bearer_token_when_configured() {
    let app = router(ServerState::with_auth_token("secret"));
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"s-1"}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("authorization", "Bearer secret")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"s-1"}"#))
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn session_and_turn_routes_use_contract_paths() {
    let app = router(ServerState::default());
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"s-1"}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::CREATED
    );
    let turn = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions/s-1/turns")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"r-1","idempotency_key":"i-1","input":"hello"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.oneshot(turn).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn cancel_returns_conflict_for_stale_version() {
    let app = router(ServerState::default());
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"s-1"}"#))
        .unwrap();
    app.clone().oneshot(create).await.unwrap();
    let turn = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions/s-1/turns")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"r-1","idempotency_key":"i-1","input":"hello"}"#,
        ))
        .unwrap();
    app.clone().oneshot(turn).await.unwrap();
    let cancel = Request::builder()
        .method("POST")
        .uri("/api/v1/turns/s-1-turn-1/cancel")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"r-2","idempotency_key":"i-2","reason":"user","state_version":1}"#,
        ))
        .unwrap();
    assert_eq!(
        app.oneshot(cancel).await.unwrap().status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn contract_create_session_fields_are_validated() {
    let app = router(ServerState::default());
    let request = Request::builder()
            .method("POST")
            .uri("/api/v1/sessions")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"session_id":"s-contract","request_id":"r-1","idempotency_key":"i-1","workspace_id":"w-1","title":"Demo","config_profile":"default"}"#,
            ))
            .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn contract_create_session_can_generate_session_id() {
    let app = router(ServerState::default());
    let request = Request::builder()
            .method("POST")
            .uri("/api/v1/sessions")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"request_id":"r-generated","idempotency_key":"i-generated","workspace_id":"w-1","title":"Demo","config_profile":"default"}"#,
            ))
            .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["session_id"], "session-r-generated");
}

#[tokio::test]
async fn cancel_rejects_missing_control_fields() {
    let app = router(ServerState::default());
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/turns/t-1/cancel")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"","idempotency_key":"","reason":"","state_version":0}"#,
        ))
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn errors_include_problem_details_fields() {
    let app = router(ServerState::default());
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions/missing/turns")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"r-404","idempotency_key":"i-404","input":"hello"}"#,
        ))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "not_found");
    assert_eq!(json["status"], 404);
    assert!(json["type"].as_str().unwrap().contains("not_found"));
    assert_eq!(json["request_id"], "r-404");
}

#[tokio::test]
async fn storage_backed_session_is_visible_to_recovery_scan() {
    let store = SqliteStore::open_in_memory().unwrap();
    let app = router(ServerState::with_storage(store.clone()));
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"persisted-session"}"#))
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::CREATED
    );

    let report = store.scan_recovery("config-default").unwrap();
    assert_eq!(report.sessions_checked, 1);
    assert_eq!(
        report.state,
        codeagent_plugin_session_management::storage::RecoveryState::Ready
    );
}

#[tokio::test]
async fn storage_backed_turn_admission_returns_accepted() {
    let store = SqliteStore::open_in_memory().unwrap();
    let app = router(ServerState::with_storage(store.clone()));
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"persisted-session"}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::CREATED
    );
    let submit = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions/persisted-session/turns")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"r-persist","idempotency_key":"i-persist","input":"hello"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.oneshot(submit).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn capabilities_endpoint_describes_supported_transports() {
    let response = router(ServerState::default())
        .oneshot(
            Request::builder()
                .uri("/api/v1/capabilities")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["protocol_version"], "codeagent.v1");
    assert!(
        json["transports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "sse")
    );
}

#[tokio::test]
async fn storage_backed_events_and_snapshot_endpoints_return_data() {
    let store = SqliteStore::open_in_memory().unwrap();
    let app = router(ServerState::with_storage(store.clone()));
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"read-session"}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::CREATED
    );
    store
        .append_event(
            "evt-1",
            "read-session",
            None,
            "turn.completed",
            1,
            Some("{}"),
            "digest",
            None,
            "runtime-now",
        )
        .unwrap();
    let events = Request::builder()
        .uri("/api/v1/sessions/read-session/events?limit=10")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(events).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["events"].as_array().unwrap().len(), 1);
    assert_eq!(json["events"][0]["sequence"], 1);

    let snapshot = Request::builder()
        .uri("/api/v1/sessions/read-session/snapshot")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(snapshot).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["session_id"], "read-session");
    assert_eq!(json["last_sequence"], 0);
}

#[tokio::test]
async fn recovery_endpoint_reports_storage_state() {
    let store = SqliteStore::open_in_memory().unwrap();
    let app = router(ServerState::with_storage(store));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/recovery")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["state"], "Ready");
}

#[tokio::test]
async fn capability_evaluation_and_approval_routes_use_gateway() {
    let state = ServerState::default();
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    let app = router(state);
    let body = r#"{
            "request_id":"req-cap-1","subject_id":"user-1","session_id":"s-1",
            "turn_id":"t-1","plugin_id":"plugin.tool","plugin_version":"1.0.0",
            "capability":"filesystem.write","action":"write","parameter_digest":"digest-1",
            "permissions":["workspace.write"],"risk":"high","policy_version":"policy-1","now":10
        }"#;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/capabilities/evaluate")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(json["decision"], "require_approval");
    let approval_id = json["approval_id"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/approvals/{approval_id}/respond"))
                .header("content-type", "application/json")
                .body(Body::from({
                    let mut approval_body: serde_json::Map<String, serde_json::Value> =
                        serde_json::from_str(body).unwrap();
                    approval_body.insert(
                        "decision".into(),
                        serde_json::Value::String("approved".into()),
                    );
                    serde_json::to_vec(&approval_body).unwrap()
                }))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/approvals/{approval_id}/authorize"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
