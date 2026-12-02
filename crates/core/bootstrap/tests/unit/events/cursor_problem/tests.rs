//! 覆盖缺失位置和 WebSocket 体积上限的同一 Problem 结构。

use super::*;
use crate::events::controls::MAX_CONTROL_RESPONSE_BYTES;
use axum::http::StatusCode;
use serde_json::Value;

#[tokio::test]
async fn missing_position_preserves_the_conflict_and_points_to_the_snapshot() {
    let response =
        EventReadError::MissingCursor.response_with_snapshot(snapshot("{}".into()), None);
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = body(response).await;
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["status"], 409);
    assert_eq!(body["cursor"], "s:7");
    assert_eq!(body["snapshot"]["last_sequence"], 7);
}

#[tokio::test]
async fn oversized_control_reply_keeps_the_problem_without_the_snapshot_or_cursor() {
    let response = EventReadError::InvalidCursor("event cursor is invalid").response_with_snapshot(
        snapshot("x".repeat(MAX_CONTROL_RESPONSE_BYTES)),
        Some(MAX_CONTROL_RESPONSE_BYTES),
    );
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body(response).await;
    assert_eq!(body["code"], "validation");
    assert_eq!(body["status"], 400);
    assert!(body.get("snapshot").is_none());
    assert!(body.get("cursor").is_none());
}

fn snapshot(snapshot_json: String) -> SessionSnapshotResponse {
    SessionSnapshotResponse {
        session_id: "s".into(),
        state: "Active".into(),
        state_version: 1,
        snapshot_id: Some("snapshot".into()),
        last_sequence: 7,
        snapshot_json: Some(snapshot_json),
        schema_version: Some("v1".into()),
        retention_until_unix_seconds: None,
        branch_catalog: None,
        model_selection: None,
        recovery: None,
    }
}

async fn body(response: Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), MAX_CONTROL_RESPONSE_BYTES)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}
