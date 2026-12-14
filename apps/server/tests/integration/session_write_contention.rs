//! 使用独立 SQLite 写连接确定性覆盖真实锁争用、释放后的重试和业务冲突。

use axum::{
    Router,
    body::{Body, to_bytes},
};
use codeagent_plugin_session_management::storage::{SessionChange, SessionCommand, SqliteStore};
use core_bootstrap::{ServerState, router};
use http::{Request, StatusCode, header};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tower::ServiceExt;

const SESSION: &str = "lock-contention-fixture";

#[tokio::test]
async fn branch_contention_retries_without_duplicating_the_branch() {
    let home = tempfile::tempdir().unwrap();
    let database = home.path().join("branch.sqlite");
    let (_, app) = fixture(&database);
    let lock = lock_writer(&database);
    let body = json!({"branch_id":"extra"});
    assert_busy(send(&app, "branches", &body).await);
    lock.execute_batch("ROLLBACK").unwrap();

    let first = send(&app, "branches", &body).await;
    assert_eq!(first.0, StatusCode::CREATED);
    assert_eq!(send(&app, "branches", &body).await, first);
    let conflict = send(
        &app,
        "branches",
        &json!({"branch_id":"extra", "fork_event_id":"another-cut"}),
    )
    .await;
    assert_business_conflict(conflict);
    assert_one_event(&database, "BranchCreated");
}

#[tokio::test]
async fn archive_contention_retries_and_preserves_the_original_versioned_receipt() {
    lifecycle_contention("archive", "SessionArchived", "Archived", false).await;
}

#[tokio::test]
async fn restore_contention_retries_and_preserves_the_original_versioned_receipt() {
    lifecycle_contention("restore", "SessionRestored", "Active", true).await;
}

async fn lifecycle_contention(route: &str, event: &str, expected: &str, seed_archived: bool) {
    let home = tempfile::tempdir().unwrap();
    let database = home.path().join("lifecycle.sqlite");
    let (store, app) = fixture(&database);
    let version = if seed_archived {
        store
            .change_session(SessionCommand {
                session_id: SESSION,
                owner_id: None,
                request_id: "seed-request",
                idempotency_key: "seed-key",
                expected_version: 0,
                change: SessionChange::Archive,
            })
            .unwrap()
            .state_version
    } else {
        0
    };
    let body =
        json!({"request_id":"same-request", "idempotency_key":"same-key", "state_version":version});
    let lock = lock_writer(&database);
    let busy = send(&app, route, &body).await;
    assert_eq!(busy.1["request_id"], "same-request");
    assert_busy(busy);
    lock.execute_batch("ROLLBACK").unwrap();

    let first = send(&app, route, &body).await;
    assert_eq!(
        first,
        (
            StatusCode::OK,
            json!({"session_id":SESSION, "state":expected, "state_version":version+1})
        )
    );
    assert_eq!(send(&app, route, &body).await, first);
    let changed =
        json!({"request_id":"new-command", "idempotency_key":"same-key", "state_version":version});
    assert_business_conflict(send(&app, route, &changed).await);
    let stale =
        json!({"request_id":"new-command", "idempotency_key":"new-key", "state_version":version});
    assert_business_conflict(send(&app, route, &stale).await);
    assert_one_event(&database, event);
}

fn fixture(path: &Path) -> (SqliteStore, Router) {
    let store = SqliteStore::open(path).unwrap();
    store.create_legacy_local_session(SESSION).unwrap();
    let app = router(ServerState::with_storage(store.clone()));
    (store, app)
}

fn lock_writer(path: &Path) -> Connection {
    let lock = Connection::open(path).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    lock
}

async fn send(app: &Router, action: &str, input: &Value) -> (StatusCode, Value) {
    let request = Request::post(format!("/api/v1/sessions/{SESSION}/{action}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(input.to_string()))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(12), app.clone().oneshot(request))
        .await
        .expect("write wait must be bounded")
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn assert_busy((status, body): (StatusCode, Value)) {
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["retryable"], true);
}

fn assert_business_conflict((status, body): (StatusCode, Value)) {
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["retryable"], false);
}

fn assert_one_event(path: &Path, fact: &str) {
    let count = Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM events WHERE session_id=?1 AND event_type=?2",
            [SESSION, fact],
            |row| row.get::<_, u64>(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}
