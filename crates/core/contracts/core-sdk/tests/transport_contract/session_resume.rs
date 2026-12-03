//! 只有与订阅会话及其持久位置一致的错误扩展可重建投影。

use super::*;
use axum::{
    extract::{Path, Query, ws::WebSocketUpgrade},
    http::StatusCode,
    response::IntoResponse,
};
use core_contracts::EventCursor;
use serde_json::Value;
use std::collections::HashMap;

fn snapshot(session: &str, state: &str, position: u32) -> Value {
    json!({"session_id":session,"state":state,"state_version":0,"last_sequence":position,
        "snapshot_id":null,"snapshot_json":null,"schema_version":null})
}

#[tokio::test]
async fn rebases_only_from_authorized_matching_cursor_error_hints() {
    let app = Router::new()
        .route(
            "/api/v1/sessions/{session}/snapshot",
            get(|Path(session): Path<String>| async move {
                Json(json!({"session_id":session,"state":"Active","state_version":0,"last_sequence":2}))
            }),
        )
        .route(
            "/api/v1/sessions/{session}/events/ws",
            get(|Path(session): Path<String>, Query(query): Query<HashMap<String, String>>, upgrade: WebSocketUpgrade| async move {
                let cursor = &query["cursor"];
                if cursor != &format!("{session}:99") {
                    let expected = if session == "valid" { 4 } else { 2 };
                    assert_eq!(cursor, &format!("{session}:{expected}"));
                    return upgrade.on_upgrade(|_| async {}).into_response();
                }
                let (status, code) = match session.as_str() {
                    "valid" => (StatusCode::BAD_REQUEST, "validation"),
                    "forbidden" => (StatusCode::FORBIDDEN, "permission_denied"),
                    "wrong-status" => (StatusCode::FORBIDDEN, "validation"),
                    "isolated" => (StatusCode::CONFLICT, "session_recovery_required"),
                    _ => (StatusCode::CONFLICT, "conflict"),
                };
                let mut problem = json!({"code":code,"retryable":false});
                if session != "legacy" {
                    problem["snapshot"] = match session.as_str() {
                        "malformed" => json!(["not a snapshot"]),
                        "foreign" => snapshot("private", "Active", 4),
                        "isolated-projection" => snapshot(&session, "RecoveryError", 4),
                        _ => snapshot(&session, "Active", 4),
                    };
                    if session != "unpaired" {
                        problem["cursor"] = match session.as_str() {
                            "foreign" => json!("private:4"),
                            "wrong-position" => json!(format!("{session}:5")),
                            _ => json!(format!("{session}:4")),
                        };
                    }
                    if session == "invalid-body" {
                        problem["snapshot"]["snapshot_json"] = json!("not valid payload JSON");
                    }
                    if session == "missing-nullable" {
                        problem["snapshot"].as_object_mut().unwrap().remove("snapshot_id");
                    }
                    if matches!(session.as_str(), "forbidden" | "wrong-status") {
                        problem["status"] = json!(400);
                        problem["snapshot"]["snapshot_json"] = json!("{\"private\":\"must-not-appear-in-debug\"}");
                    }
                }
                (status, Json(problem)).into_response()
            }),
        );
    let (address, task) = listen(app).await;
    let client = Client::connect(address, Some("read-token")).await.unwrap();
    for (name, expected) in [
        ("valid", 4),
        ("legacy", 2),
        ("malformed", 2),
        ("unpaired", 2),
        ("invalid-body", 2),
        ("missing-nullable", 2),
        ("foreign", 2),
        ("wrong-position", 2),
        ("isolated-projection", 2),
    ] {
        let session = SessionId::from(name);
        let cursor = EventCursor::new(session.clone(), 99).unwrap();
        let resumed = client
            .resume_events(&session, SubscriptionTransport::WebSocket, Some(&cursor))
            .await
            .unwrap();
        assert!(resumed.reset_projection);
        assert_eq!(resumed.snapshot.last_sequence, expected, "{name}");
        assert_eq!(resumed.subscription.cursor().sequence(), expected, "{name}");
    }
    for (name, status, code) in [
        ("forbidden", 403, "permission_denied"),
        ("wrong-status", 403, "validation"),
        ("isolated", 409, "session_recovery_required"),
    ] {
        let session = SessionId::from(name);
        let cursor = EventCursor::new(session.clone(), 99).unwrap();
        let Err(error) = client
            .resume_events(&session, SubscriptionTransport::WebSocket, Some(&cursor))
            .await
        else {
            panic!("{name} was not rejected");
        };
        assert!(error.event_cursor_reset(&session).is_none());
        let ClientError::Api(error) = error else {
            panic!("{name} did not retain its Problem Details");
        };
        assert_eq!((error.status, error.code.as_str()), (status, code));
        assert!(!format!("{error:?}").contains("must-not-appear-in-debug"));
    }
    task.abort();
}
