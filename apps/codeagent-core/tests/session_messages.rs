//! 已提交助手输出的 HTTP 契约。

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::{LocalService, ServerState, device_credentials::TokenScope, router};
use core_contracts::{SessionMessageQuery, SessionMessageReader, TurnId};
use serde_json::Value;
use tower::ServiceExt;

#[path = "support/recovery_http.rs"]
mod http;

const TOKEN: &str = "Bearer device-token";
const NOW: &str = "2026-11-22T00:00:00Z";

async fn fixture() -> (SqliteStore, Router, String, TurnId) {
    fixture_with_store(SqliteStore::open_in_memory().unwrap()).await
}

async fn fixture_with_store(store: SqliteStore) -> (SqliteStore, Router, String, TurnId) {
    store
        .create_workspace(
            "workspace",
            "owner",
            "../../crates/core/runtime/bootstrap",
            "local",
            NOW,
        )
        .unwrap();
    for session in ["source", "other"] {
        store
            .create_session(session, "workspace", "config", "2027-02-20T00:00:00Z", NOW)
            .unwrap();
        store
            .create_branch(
                &format!("branch-{session}"),
                session,
                None,
                "genesis",
                "config",
                "{}",
                NOW,
            )
            .unwrap();
    }
    let mut state = ServerState::try_with_storage(store.clone()).unwrap();
    state.auth_token = Some(TOKEN["Bearer ".len()..].into());
    let app = router(state.clone());
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/v1/sessions/source/turns")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, TOKEN)
                .body(Body::from(r#"{"request_id":"r","idempotency_key":"k","input":"hello","client_capabilities":[]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let turn: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    let turn_id = TurnId::from(turn["turn_id"].as_str().unwrap());
    state
        .finish_turn_with_output(
            &turn_id,
            turn["state_version"].as_i64().unwrap(),
            "答复\n<script>",
        )
        .unwrap();
    let completion = store
        .read_events("source", 0, 10)
        .unwrap()
        .into_iter()
        .find(|event| event.event_type == "TurnCompleted")
        .unwrap();
    let payload: Value = serde_json::from_str(completion.payload_json.as_deref().unwrap()).unwrap();
    (
        store,
        app,
        payload["output_message_id"].as_str().unwrap().into(),
        turn_id,
    )
}

#[tokio::test]
async fn fetches_committed_output_only_in_its_authenticated_session() {
    let (_, app, message, turn_id) = fixture().await;
    let canonical = format!("/api/v1/sessions/source/messages/{message}");
    let wrong_session = format!("/api/v1/sessions/other/messages/{message}");
    for (path, credentials, expected) in [
        (canonical.as_str(), None, StatusCode::UNAUTHORIZED),
        (
            canonical.as_str(),
            Some("Bearer wrong"),
            StatusCode::UNAUTHORIZED,
        ),
        (wrong_session.as_str(), Some(TOKEN), StatusCode::NOT_FOUND),
        (canonical.as_str(), Some(TOKEN), StatusCode::OK),
    ] {
        let mut request = Request::get(path);
        if let Some(credentials) = credentials {
            request = request.header(header::AUTHORIZATION, credentials);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(body["session_id"], "source");
            assert_eq!(body["turn_id"], turn_id.as_str());
            assert_eq!(body["message_id"], message);
            assert_eq!(body["text"], "答复\n<script>");
        }
    }
}

#[tokio::test]
async fn a_completed_turn_does_not_publish_arbitrary_assistant_rows() {
    let (store, app, _, turn_id) = fixture().await;
    store
        .create_message(
            "unpublished",
            "source",
            "branch-source",
            Some(turn_id.as_str()),
            "assistant",
            Some(r#""private""#),
            "digest",
            NOW,
        )
        .unwrap();
    let response = app
        .oneshot(
            Request::get("/api/v1/sessions/source/messages/unpublished")
                .header(header::AUTHORIZATION, TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reading_completed_output_checks_ownership_in_its_query() {
    let (store, _, message, turn) = fixture().await;
    let query = SessionMessageQuery {
        session_id: "source",
        message_id: &message,
        owner_id: Some("different-owner"),
    };
    assert!(store.completed_message(query).unwrap().is_none());
    let output = store
        .completed_message(SessionMessageQuery {
            owner_id: Some("owner"),
            ..query
        })
        .unwrap()
        .unwrap();
    assert_eq!(output.turn_id, turn.as_str());
    assert_eq!(output.text, "答复\n<script>");
}

#[tokio::test]
async fn production_message_and_branch_ports_enforce_device_session_scope() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("db");
    std::fs::create_dir(&db).unwrap();
    let (store, router, message, _) =
        fixture_with_store(SqliteStore::open(db.join("codeagent.sqlite")).unwrap()).await;
    // 已完成消息属于另外一个主体。设备只可以在自己的 Session 创建分支。
    store
        .create_workspace(
            "device",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "local",
            NOW,
        )
        .unwrap();
    store
        .create_session(
            "device-session",
            "device",
            "config",
            "2027-02-20T00:00:00Z",
            NOW,
        )
        .unwrap();
    store
        .create_branch(
            "branch-device-session",
            "device-session",
            None,
            "genesis",
            "config",
            "{}",
            NOW,
        )
        .unwrap();
    drop(router);
    drop(store);

    let service = LocalService::open(
        directory.path(),
        "127.0.0.1:0".parse().unwrap(),
        http::TOKEN,
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("test", "local-user", "keychain:test")
        .unwrap();
    let token = credentials
        .issue_token(
            "test",
            &[TokenScope::Read, TokenScope::Write],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    drop(credentials);
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let message_path = format!("/api/v1/sessions/source/messages/{message}");
    let launcher = http::request(address, "GET", &message_path, "").await;
    assert_eq!(http::json_body(&launcher)["text"], "答复\n<script>");
    let secret = Some(token.expose_secret());
    let denied = http::request_with_token(address, "GET", &message_path, secret, "").await;
    assert!(denied.starts_with("HTTP/1.1 404"), "{denied}");
    assert!(denied.contains("cache-control: no-store"), "{denied}");

    let branch = r#"{"branch_id":"experiment"}"#;
    for (session, status) in [
        ("source", "404"),
        ("device-session", "201"),
        ("device-session", "201"),
    ] {
        let path = format!("/api/v1/sessions/{session}/branches");
        let response = http::request_with_token(address, "POST", &path, secret, branch).await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}
