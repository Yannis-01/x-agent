//! 旧版启动器接口仍使用其真实的 HTTP 入口及当前审批存储代次。

use super::*;

fn capability(risk: &str) -> Value {
    json!({
        "request_id": "request",
        "subject_id": "local-user",
        "session_id": SESSION,
        "turn_id": "turn",
        "plugin_id": "plugin",
        "plugin_version": "1.0.0",
        "capability": "filesystem.write",
        "action": "write",
        "parameter_digest": "digest",
        "permissions": ["workspace.write"],
        "risk": risk,
        "policy_version": "policy-1"
    })
}

async fn submit(state: &ServerState, path: &str, body: &Value) -> Response {
    request(state, "POST", path.into(), Body::from(body.to_string())).await
}

fn allow_fixture_capability(state: &ServerState) {
    state
        .lock_policy()
        .unwrap()
        .register_permissions("plugin", ["workspace.write".to_owned()]);
}

#[tokio::test]
async fn legacy_policy_evaluation_and_approval_endpoints_use_the_mounted_store() {
    let (_runtime, _fiber, state, probe) = fixture().await;
    let evaluation = "/api/v1/capabilities/evaluate";
    let denied = submit(&state, evaluation, &capability("low")).await;
    assert_eq!(denied.status(), StatusCode::OK);
    assert_eq!(json_body(denied).await["decision"], "deny");
    allow_fixture_capability(&state);
    let allowed = submit(&state, evaluation, &capability("low")).await;
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(json_body(allowed).await["decision"], "allow");

    let high = capability("high");
    let created = submit(&state, evaluation, &high).await;
    assert_eq!(created.status(), StatusCode::OK);
    let body = json_body(created).await;
    let approval = body["approval_id"].as_str().unwrap();
    assert!(approval.starts_with("approval-http-"));
    let authorize = format!("/api/v1/approvals/{approval}/authorize");
    assert_eq!(
        json_body(submit(&state, &authorize, &high).await).await["decision"],
        "require_approval"
    );

    let mut decision = high.clone();
    decision["decision"] = json!("approved");
    decision["idempotency_key"] = json!("idem");
    decision["turn_state_version"] = json!(7);
    let respond = format!("/api/v1/approvals/{approval}/respond");
    for _ in 0..2 {
        assert_eq!(
            submit(&state, &respond, &decision).await.status(),
            StatusCode::ACCEPTED
        );
    }
    assert_eq!(
        json_body(submit(&state, &authorize, &high).await).await["decision"],
        "allow"
    );
    assert_eq!(
        *probe.calls.lock().unwrap(),
        [
            "audit-deny",
            "audit-allow",
            "create-legacy",
            "verify-pending",
            "replay",
            "commit",
            "replay",
            "verify-approved"
        ]
    );
}

#[tokio::test]
async fn retired_approval_store_cannot_fall_back_to_sqlite_or_memory_for_legacy_endpoints() {
    let (_runtime, fiber, state, probe) = fixture().await;
    allow_fixture_capability(&state);
    let evaluation = "/api/v1/capabilities/evaluate";
    let high = capability("high");
    let created = submit(&state, evaluation, &high).await;
    assert_eq!(created.status(), StatusCode::OK);
    let body = json_body(created).await;
    let approval = body["approval_id"].as_str().unwrap();
    fiber.dispose().await.unwrap();

    let mut decision = high.clone();
    decision["decision"] = json!("cancelled");
    decision["idempotency_key"] = json!("idem");
    decision["turn_state_version"] = json!(7);
    for response in [
        submit(&state, evaluation, &capability("low")).await,
        submit(&state, evaluation, &high).await,
        submit(
            &state,
            &format!("/api/v1/approvals/{approval}/respond"),
            &decision,
        )
        .await,
        submit(
            &state,
            &format!("/api/v1/approvals/{approval}/authorize"),
            &high,
        )
        .await,
    ] {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(*probe.calls.lock().unwrap(), ["create-legacy"]);
}

#[tokio::test]
async fn unsuccessful_legacy_creation_does_not_leave_a_pending_gateway_approval() {
    let (_runtime, _fiber, state, probe) = fixture().await;
    allow_fixture_capability(&state);
    probe.reject_legacy_creation.store(true, Ordering::Relaxed);
    let high = capability("high");
    let response = submit(&state, "/api/v1/capabilities/evaluate", &high).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(response).await["retryable"], true);
    let rejected_id = probe.last_legacy_approval.lock().unwrap().clone().unwrap();
    let path = format!("/api/v1/approvals/{rejected_id}/authorize");
    assert_eq!(
        submit(&state, &path, &high).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(*probe.calls.lock().unwrap(), ["create-legacy"]);
}
