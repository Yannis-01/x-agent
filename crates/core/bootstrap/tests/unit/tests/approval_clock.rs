//! 验证 HTTP 请求不能指定审批有效期使用的时间。

use super::*;
use axum::Router;
use codeagent_plugin_authorization_and_approval::gateway::{
    CapabilityRequest, PolicyDecision, RiskLevel,
};
use serde_json::{Value, json};
use std::time::UNIX_EPOCH;

fn approval_router() -> Router {
    router(registered_approval_state())
}

fn registered_approval_state() -> ServerState {
    let state = ServerState::default();
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    state
}

fn capability_request() -> Value {
    json!({
        "request_id": "req-clock",
        "subject_id": "user-1",
        "session_id": "s-1",
        "turn_id": "t-1",
        "plugin_id": "plugin.tool",
        "plugin_version": "1.0.0",
        "capability": "filesystem.write",
        "action": "write",
        "parameter_digest": "digest-1",
        "permissions": ["workspace.write"],
        "risk": "high",
        "policy_version": "policy-1"
    })
}

async fn post(app: &Router, path: &str, body: &Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let payload = to_bytes(response.into_body(), 4096).await.unwrap();
    let payload = serde_json::from_slice(&payload)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&payload).into_owned()));
    (status, payload)
}

#[tokio::test]
async fn capability_evaluation_computes_expiry_without_client_time() {
    let app = approval_router();
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (status, decision) =
        post(&app, "/api/v1/capabilities/evaluate", &capability_request()).await;
    let after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(decision["decision"], "require_approval");
    assert!((before + 300..=after + 300).contains(&decision["expires_at"].as_u64().unwrap()));
}

#[tokio::test]
async fn legacy_client_time_is_ignored_throughout_approval() {
    let app = approval_router();
    let mut capability = capability_request();
    capability["now"] = json!(1);
    let (status, decision) = post(&app, "/api/v1/capabilities/evaluate", &capability).await;
    assert_eq!(status, StatusCode::OK);
    let approval_id = decision["approval_id"].as_str().unwrap();

    capability["now"] = json!(u64::MAX);
    let mut respond = capability.clone();
    respond["decision"] = json!("approved");
    let (status, _) = post(
        &app,
        &format!("/api/v1/approvals/{approval_id}/respond"),
        &respond,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let (status, decision) = post(
        &app,
        &format!("/api/v1/approvals/{approval_id}/authorize"),
        &capability,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(decision["decision"], "allow");
}

#[tokio::test]
async fn expired_approval_remains_expired_with_legacy_client_time() {
    let state = registered_approval_state();
    let mut capability = capability_request();
    capability["now"] = json!(1);
    let request = CapabilityRequest {
        request_id: "req-clock".into(),
        subject_id: "user-1".into(),
        session_id: "s-1".into(),
        turn_id: "t-1".into(),
        plugin_id: "plugin.tool".into(),
        plugin_version: "1.0.0".into(),
        capability: "filesystem.write".into(),
        action: "write".into(),
        parameter_digest: "digest-1".into(),
        permissions: ["workspace.write".into()].into(),
        risk: RiskLevel::High,
        policy_version: "policy-1".into(),
        now: 1,
    };
    let approval_id = {
        let mut gateway = state.capability_gateway.lock().unwrap();
        let PolicyDecision::RequireApproval { approval_id, .. } =
            gateway.evaluate(&request).unwrap()
        else {
            panic!("high risk must require approval");
        };
        gateway
            .respond(&approval_id, &request, ApprovalResponse::Approved)
            .unwrap();
        approval_id
    };
    let (status, _) = post(
        &router(state),
        &format!("/api/v1/approvals/{approval_id}/authorize"),
        &capability,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}
