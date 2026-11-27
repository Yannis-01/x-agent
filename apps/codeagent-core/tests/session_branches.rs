//! 首版分支的创建、写入和重启回执。

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::{ServerState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const BRANCHES: &str = "/api/v1/sessions/source/branches";
const TURNS: &str = "/api/v1/sessions/source/turns";

#[tokio::test]
async fn session_snapshot_returns_a_current_branch_catalog_without_a_materialized_snapshot() {
    let store = SqliteStore::open_in_memory().unwrap();
    for session in ["source", "other"] {
        store.create_legacy_local_session(session).unwrap();
    }
    let mut state = ServerState::try_with_storage(store.clone()).unwrap();
    state.auth_token = Some("token".into());
    let app = router(state);
    let initial = snapshot(&app).await;
    assert!(initial["snapshot_json"].is_null());
    assert_eq!(
        initial["branch_catalog"],
        json!({"last_sequence":0, "branches":[{
            "branch_id":"branch-source", "parent_branch_id":null, "latest_fork_event_id":"genesis"
        }]})
    );
    let (status, turn) = post(
        &app,
        TURNS,
        &json!({"request_id":"p","idempotency_key":"p","input":"parent"}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let turn_id = turn["turn_id"].as_str().unwrap();
    let event = store
        .read_events("source", 0, 20)
        .unwrap()
        .into_iter()
        .rfind(|event| event.turn_id.as_deref() == Some(turn_id))
        .unwrap()
        .event_id;
    let (status, _) = post(
        &app,
        BRANCHES,
        &json!({"branch_id":"child","parent_branch_id":"branch-source","fork_event_id":event}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let latest = snapshot(&app).await;
    assert_eq!(latest["last_sequence"], 0);
    assert!(latest["branch_catalog"]["last_sequence"].as_i64().unwrap() > 0);
    assert_eq!(
        latest["branch_catalog"]["branches"],
        json!([
            {"branch_id":"branch-source", "parent_branch_id":null, "latest_fork_event_id":event},
            {"branch_id":"child", "parent_branch_id":"branch-source", "latest_fork_event_id":"branch:child:created"}
        ])
    );
}

async fn snapshot(app: &Router) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v1/sessions/source/snapshot")
                .header(header::AUTHORIZATION, "Bearer token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn a_preexisting_fork_cannot_gain_history_from_a_later_event() {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("source").unwrap();
    let mut state = ServerState::try_with_storage(store.clone()).unwrap();
    state.auth_token = Some("token".into());
    let app = router(state.clone());
    let (status, first) = post(
        &app,
        TURNS,
        &json!({
            "request_id":"parent", "idempotency_key":"parent", "input":"parent input",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = first["turn_id"].as_str().unwrap();
    let version = first["state_version"].as_i64().unwrap();
    let future = format!("{id}:state:{}", version + 2);
    let now = "2026-11-22T00:00:00Z";
    // 旧版允许先保存一个尚未提交的切点。
    store
        .create_branch(
            "legacy",
            "source",
            Some("branch-source"),
            &future,
            "config-default",
            "{}",
            now,
        )
        .unwrap();
    store
        .append_event(
            "branch:legacy:created",
            "source",
            None,
            "BranchCreated",
            1,
            Some(r#"{"branch_id":"legacy"}"#),
            "legacy-digest",
            None,
            now,
        )
        .unwrap();
    let completed = state
        .finish_turn_with_output(&id.into(), version, "later response")
        .unwrap();
    assert_eq!(future, format!("{id}:state:{}", completed.state_version));
    let (status, child) = post(&app, TURNS, &json!({
        "request_id":"child", "idempotency_key":"child", "input":"child question", "branch_id":"legacy",
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let context = store
        .load_turn_conversation(child["turn_id"].as_str().unwrap(), 1024)
        .unwrap()
        .unwrap();
    assert!(context.history.is_empty());
}

#[tokio::test]
async fn a_fork_uses_only_facts_from_its_parent_and_inherits_history_up_to_the_cut() {
    let store = SqliteStore::open_in_memory().unwrap();
    for session in ["source", "other"] {
        store.create_legacy_local_session(session).unwrap();
    }
    let mut state = ServerState::try_with_storage(store.clone()).unwrap();
    state.auth_token = Some("token".into());
    let app = router(state.clone());
    let (status, first) = post(
        &app,
        TURNS,
        &json!({
            "request_id":"prior", "idempotency_key":"prior", "input":"before fork",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let first_id = first["turn_id"].as_str().unwrap();
    let completed = state
        .finish_turn_with_output(
            &first_id.into(),
            first["state_version"].as_i64().unwrap(),
            "first answer",
        )
        .unwrap();
    let fork = format!("{first_id}:state:{}", completed.state_version);

    let (status, later) = post(
        &app,
        TURNS,
        &json!({
            "request_id":"later", "idempotency_key":"later", "input":"after fork",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    state
        .finish_turn_with_output(
            &later["turn_id"].as_str().unwrap().into(),
            later["state_version"].as_i64().unwrap(),
            "later answer",
        )
        .unwrap();
    let (status, _) = post(
        &app,
        "/api/v1/sessions/other/branches",
        &json!({
            "branch_id":"b", "parent_branch_id":"branch-other", "fork_event_id":fork,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        post(
            &app,
            BRANCHES,
            &json!({
                "branch_id":"experiment", "parent_branch_id":"branch-source", "fork_event_id":fork,
            })
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        post(
            &app,
            BRANCHES,
            &json!({
                "branch_id":"bad-sibling", "parent_branch_id":"experiment", "fork_event_id":fork,
            })
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (status, child) = post(&app, TURNS, &json!({
        "request_id":"child", "idempotency_key":"child", "input":"child question", "branch_id":"experiment",
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let context = store
        .load_turn_conversation(child["turn_id"].as_str().unwrap(), 1024)
        .unwrap()
        .unwrap();
    assert_eq!(
        context.history,
        [["before fork".to_owned(), "first answer".to_owned()]]
    );
    let child_id = child["turn_id"].as_str().unwrap();
    let completed = state
        .finish_turn_with_output(
            &child_id.into(),
            child["state_version"].as_i64().unwrap(),
            "child answer",
        )
        .unwrap();
    let fork = format!("{child_id}:state:{}", completed.state_version);
    assert_eq!(
        post(
            &app,
            BRANCHES,
            &json!({
                "branch_id":"nested", "parent_branch_id":"experiment", "fork_event_id":fork,
            })
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (status, nested) = post(&app, TURNS, &json!({
        "request_id":"nested", "idempotency_key":"nested", "input":"nested question", "branch_id":"nested",
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let context = store
        .load_turn_conversation(nested["turn_id"].as_str().unwrap(), 1024)
        .unwrap()
        .unwrap();
    assert_eq!(
        context.history,
        [
            ["before fork".to_owned(), "first answer".to_owned()],
            ["child question".to_owned(), "child answer".to_owned()]
        ]
    );
}

async fn post(app: &Router, path: &str, body: &Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn branch_and_turn_retries_are_bound_to_the_original_branch_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("branches.sqlite");
    let branch = json!({"branch_id":"experiment","parent_branch_id":"branch-source"});
    let turn =
        json!({"request_id":"r","idempotency_key":"k","input":"试验","branch_id":"experiment"});
    let accepted = {
        let store = SqliteStore::open(&path).unwrap();
        for session in ["source", "other"] {
            store.create_legacy_local_session(session).unwrap();
        }
        let mut service = ServerState::try_with_storage(store).unwrap();
        service.auth_token = Some("token".into());
        let app = router(service);
        let (status, created) = post(&app, BRANCHES, &branch).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["branch_id"], "experiment");
        let (status, accepted) = post(&app, TURNS, &turn).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        accepted
    };
    let db = rusqlite::Connection::open(&path).unwrap();
    let persisted: (String, String) = db
        .query_row(
            "SELECT t.branch_id, m.branch_id FROM turns t
             JOIN messages m ON m.message_id = t.input_message_id WHERE t.turn_id = ?1",
            [accepted["turn_id"].as_str().unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(persisted, ("experiment".into(), "experiment".into()));

    let store = SqliteStore::open(&path).unwrap();
    let mut service = ServerState::try_with_storage(store.clone()).unwrap();
    service.auth_token = Some("token".into());
    let app = router(service);
    assert!(matches!(
        post(&app, BRANCHES, &branch).await.0,
        StatusCode::CREATED | StatusCode::CONFLICT
    ));
    assert_eq!(
        post(&app, TURNS, &turn).await,
        (StatusCode::ACCEPTED, accepted)
    );
    let mut changed = turn;
    changed["branch_id"] = json!("branch-source");
    assert_eq!(post(&app, TURNS, &changed).await.0, StatusCode::CONFLICT);
    assert_eq!(
        store
            .read_events("source", 0, 20)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "BranchCreated")
            .count(),
        1
    );
}
