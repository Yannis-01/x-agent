//! 会话归档的公开协议、持久幂等和接纳门禁。

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::{ServerState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

fn setup() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    seed(&store);
    store
}

fn seed(store: &SqliteStore) {
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace(
            "w",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "p",
            now,
        )
        .unwrap();
    store.create_session("s", "w", "p", now, now).unwrap();
    store
        .create_branch_checked("branch-s", "s", None, None)
        .unwrap();
}

fn app(store: &SqliteStore) -> Router {
    let mut state = ServerState::try_with_storage(store.clone()).unwrap();
    state.auth_token = Some("test-token".into());
    router(state)
}

async fn post(app: &Router, path: &str, body: Value, authorized: bool) -> (StatusCode, Value) {
    let mut request = Request::post(path).header("content-type", "application/json");
    if authorized {
        request = request.header("authorization", "Bearer test-token");
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn command(name: &str, version: i64) -> Value {
    json!({"request_id": name, "idempotency_key": name, "state_version": version})
}

fn submit() -> Value {
    json!({"request_id": "turn", "idempotency_key": "turn", "input": "hello"})
}

#[tokio::test]
async fn archived_session_blocks_new_turns_and_replays_receipts_across_restart() {
    let store = setup().with_snapshot_thresholds(1, 10_485_760).unwrap();
    let initial = app(&store);
    let archive = "/api/v1/sessions/s/archive";
    let restore = "/api/v1/sessions/s/restore";
    let turns = "/api/v1/sessions/s/turns";
    let (status, first) = post(&initial, archive, command("archive", 0), true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        first,
        json!({"session_id":"s","state":"Archived","state_version":1})
    );
    let snapshot = store
        .read_session_snapshot("s", None, "v1")
        .unwrap()
        .unwrap()
        .snapshot
        .unwrap();
    let snapshot_data: Value = serde_json::from_str(&snapshot.snapshot_json).unwrap();
    assert_eq!(snapshot_data["session"]["state"], "Archived");
    assert_eq!(
        post(&initial, turns, submit(), true).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        post(
            &initial,
            "/api/v1/sessions/s/branches",
            json!({"branch_id":"new-branch"}),
            true
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    drop(initial);
    let restarted = app(&store);
    assert_eq!(
        post(&restarted, archive, command("archive", 0), true).await,
        (StatusCode::OK, first.clone())
    );
    assert_eq!(
        post(&restarted, restore, command("archive", 1), true)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        post(&restarted, restore, command("restore-stale", 0), true)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (status, second) = post(&restarted, restore, command("restore", 1), true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["state_version"], 2);
    assert_eq!(second["state"], "Active");
    assert_eq!(
        post(&restarted, archive, command("archive", 0), true).await,
        (StatusCode::OK, first)
    );
    assert_eq!(
        post(&restarted, turns, submit(), true).await.0,
        StatusCode::ACCEPTED
    );
    let facts = store.read_events("s", 0, 20).unwrap();
    assert_eq!(
        facts
            .iter()
            .filter(|event| event.event_type == "SessionArchived")
            .count(),
        1
    );
    assert_eq!(
        facts
            .iter()
            .filter(|event| event.event_type == "SessionRestored")
            .count(),
        1
    );
}

#[tokio::test]
async fn archive_requires_write_auth_and_keeps_a_running_session_intact() {
    let store = setup();
    let app = app(&store);
    let archive = "/api/v1/sessions/s/archive";
    assert_eq!(
        post(&app, archive, command("anonymous", 0), false).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(&app, "/api/v1/sessions/s/turns", submit(), true)
            .await
            .0,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(&app, archive, command("active", 0), true).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        store
            .read_session_snapshot("s", None, "v1")
            .unwrap()
            .unwrap()
            .state_version,
        0
    );
}

#[tokio::test]
async fn failed_archive_fact_rolls_back_state_and_releases_the_idempotency_key() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("session.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    seed(&store);
    let connection = rusqlite::Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_archive BEFORE INSERT ON events
         WHEN NEW.event_type = 'SessionArchived'
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
    let app = app(&store);
    let archive = "/api/v1/sessions/s/archive";
    assert!(
        !post(&app, archive, command("retry", 0), true)
            .await
            .0
            .is_success()
    );
    let view = store
        .read_session_snapshot("s", None, "v1")
        .unwrap()
        .unwrap();
    assert_eq!((view.state.as_str(), view.state_version), ("Active", 0));
    connection
        .execute_batch("DROP TRIGGER reject_archive")
        .unwrap();
    assert_eq!(
        post(&app, archive, command("retry", 0), true).await.0,
        StatusCode::OK
    );
}
