//! 通过 HTTP 验证审批绑定、版本与持久幂等回执。

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use codeagent_plugin_session_management::storage::{
    MessageTurnAdmission, SqliteStore, TurnVersion,
};
use core_bootstrap::{ServerState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn post(app: &Router, path: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .header("authorization", "Bearer approval-test")
        .body(Body::from(body.to_string()))
        .unwrap();
    let result = app.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let body = to_bytes(result.into_body(), 8192).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn state(store: SqliteStore) -> ServerState {
    let mut state = ServerState::try_with_storage(store).unwrap();
    // 独立 router 不再提供会话创建路由；直接在存储里播种审批所需的会话与 Turn。
    let store = state.storage.as_ref().unwrap();
    if store
        .read_events("approval-session", 0, 1)
        .unwrap()
        .is_empty()
    {
        let now = "2026-01-01T00:00:00Z";
        store
            .create_workspace("workspace-local", "local-user", "", "cfg", now)
            .unwrap();
        store
            .create_session(
                "approval-session",
                "workspace-local",
                "cfg",
                "2027-01-01T00:00:00Z",
                now,
            )
            .unwrap();
        store
            .create_branch(
                "branch",
                "approval-session",
                None,
                "event",
                "cfg",
                "{}",
                now,
            )
            .unwrap();
        store
            .admit_local_turn(
                MessageTurnAdmission {
                    turn_id: "test-turn",
                    session_id: "approval-session",
                    branch_id: "branch",
                    input_message_id: "message",
                    config_snapshot_id: "cfg",
                    plugin_versions_json: "{}",
                    secret_reference_versions_json: "{}",
                    budget_snapshot_json: "{}",
                    queue_entry_id: "queue",
                    request_id: "test-turn",
                    idempotency_key: "test-turn",
                    input_reference: "input",
                    role: "user",
                    content_json: Some("\"hello\""),
                    content_digest: "digest",
                    now,
                },
                TurnVersion {
                    state: "Running",
                    version: 2,
                },
                "[]",
                None,
            )
            .unwrap();
    }
    state.auth_token = Some("approval-test".into());
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions("plugin.text", ["text.transform".to_owned()]);
    state
}

async fn fixture() -> Value {
    json!({
        "request_id":"evaluate", "subject_id":"local-user", "session_id":"approval-session",
        "turn_id":"test-turn", "plugin_id":"plugin.text", "plugin_version":"1.0.0",
        "capability":"text.transform", "action":"uppercase", "parameter_digest":"fixture-digest",
        "permissions":["text.transform"], "risk":"high", "policy_version":"test-policy",
    })
}

#[tokio::test]
async fn bound_decision_is_replayed_after_restart_without_restoring_live_permission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approval.sqlite");
    let app = router(state(SqliteStore::open(&path).unwrap()));
    let binding = fixture().await;
    let (status, evaluation) = post(&app, "/api/v1/capabilities/evaluate", &binding).await;
    assert_eq!(status, StatusCode::OK);
    let approval = evaluation["approval_id"].as_str().unwrap();
    let respond = format!("/api/v1/approvals/{approval}/respond");
    let authorize = format!("/api/v1/approvals/{approval}/authorize");
    let mut decision = binding.clone();
    decision["request_id"] = json!("respond");
    decision["idempotency_key"] = json!("respond-key");
    decision["decision"] = json!("approved");
    decision["turn_state_version"] = json!(1);
    let mut invalid = decision.clone();
    invalid["turn_state_version"] = json!(2);
    invalid["unknown_metadata"] = json!("private-input");
    let (status, error) = post(&app, &respond, &invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["code"], "validation");
    assert!(!error.to_string().contains("unknown_metadata"));
    assert_eq!(
        post(&app, &respond, &decision).await.0,
        StatusCode::CONFLICT
    );
    decision["turn_state_version"] = json!(2);
    let result = post(&app, &respond, &decision).await;
    assert_eq!(result.0, StatusCode::ACCEPTED);
    assert_eq!(post(&app, &respond, &decision).await, result);
    assert_eq!(
        post(&app, &authorize, &binding).await.1["decision"],
        "allow"
    );
    drop(app);

    let reopened = SqliteStore::open(path).unwrap();
    let facts = reopened.read_events("approval-session", 0, 32).unwrap();
    assert_eq!(
        facts
            .iter()
            .filter(|event| event.event_type == "ApprovalRequested")
            .count(),
        1
    );
    assert_eq!(
        facts
            .iter()
            .filter(|event| event.event_type == "ApprovalResolved")
            .count(),
        1
    );
    let restarted = router(state(reopened));
    assert_eq!(post(&restarted, &respond, &decision).await, result);
    assert_eq!(
        post(&restarted, &authorize, &binding).await.0,
        StatusCode::NOT_FOUND
    );
    decision["decision"] = json!("denied");
    assert_eq!(
        post(&restarted, &respond, &decision).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn authorization_requires_a_committed_approval_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approval.sqlite");
    let app = router(state(SqliteStore::open(&path).unwrap()));
    let binding = fixture().await;
    let (status, evaluation) = post(&app, "/api/v1/capabilities/evaluate", &binding).await;
    assert_eq!(status, StatusCode::OK);
    let approval = evaluation["approval_id"].as_str().unwrap();
    let respond = format!("/api/v1/approvals/{approval}/respond");
    let authorize = format!("/api/v1/approvals/{approval}/authorize");
    let mut decision = binding.clone();
    decision["request_id"] = json!("respond");
    decision["idempotency_key"] = json!("respond-key");
    decision["decision"] = json!("approved");
    decision["turn_state_version"] = json!(2);
    let database = rusqlite::Connection::open(&path).unwrap();
    let expiry: String = database
        .query_row(
            "SELECT expires_at FROM approval_requests WHERE approval_id = ?1",
            [approval],
            |row| row.get(0),
        )
        .unwrap();
    database.execute(
        "UPDATE approval_requests SET expires_at = '1970-01-01T00:00:00Z' WHERE approval_id = ?1",
        [approval],
    ).unwrap();
    assert_eq!(
        post(&app, &respond, &decision).await.0,
        StatusCode::CONFLICT
    );
    database
        .execute(
            "UPDATE approval_requests SET expires_at = ?2 WHERE approval_id = ?1",
            [approval, &expiry],
        )
        .unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER reject_approval_fact BEFORE INSERT ON audit_records
         WHEN NEW.action = 'approval.respond'
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();

    assert_eq!(
        post(&app, &respond, &decision).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        post(&app, &authorize, &binding).await.1["decision"],
        "require_approval"
    );
    database
        .execute_batch("DROP TRIGGER reject_approval_fact")
        .unwrap();
    assert_eq!(
        post(&app, &respond, &decision).await.0,
        StatusCode::ACCEPTED
    );
    database
        .execute(
            "UPDATE approval_requests SET state = 'Denied' WHERE approval_id = ?1",
            [approval],
        )
        .unwrap();
    assert_eq!(
        post(&app, &authorize, &binding).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn legacy_negative_decisions_are_terminal_and_replay_the_exact_receipt() {
    for outcome in ["denied", "cancelled"] {
        let store = SqliteStore::open_in_memory().unwrap();
        let app = router(state(store.clone()));
        let binding = fixture().await;
        let (status, evaluation) = post(&app, "/api/v1/capabilities/evaluate", &binding).await;
        assert_eq!(status, StatusCode::OK);
        let approval = evaluation["approval_id"].as_str().unwrap();
        let respond = format!("/api/v1/approvals/{approval}/respond");
        let authorize = format!("/api/v1/approvals/{approval}/authorize");
        let mut decision = binding.clone();
        decision["request_id"] = json!("respond");
        decision["idempotency_key"] = json!("respond-key");
        decision["decision"] = json!(outcome);
        decision["turn_state_version"] = json!(2);
        let receipt = post(&app, &respond, &decision).await;
        assert_eq!(receipt.0, StatusCode::ACCEPTED);
        assert_eq!(post(&app, &respond, &decision).await, receipt);
        let (status, authorization) = post(&app, &authorize, &binding).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(authorization["decision"], "deny");

        decision["decision"] = json!("approved");
        assert_eq!(
            post(&app, &respond, &decision).await.0,
            StatusCode::CONFLICT
        );
        let facts = store.read_events("approval-session", 0, 32).unwrap();
        assert_eq!(
            facts
                .iter()
                .filter(|fact| fact.event_type == "ApprovalResolved")
                .count(),
            1
        );
    }
}
