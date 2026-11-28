//! Turn 接纳的公开响应和持久化失败测试。

use super::*;

#[path = "admission/durable.rs"]
mod durable;

fn submit_request(session_id: &str, number: u32) -> Request<Body> {
    submit_with_capabilities(session_id, number, &[])
}

fn submit_with_capabilities(session_id: &str, number: u32, capabilities: &[&str]) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{session_id}/turns"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "request_id": format!("r-{number}"),
                "idempotency_key": format!("i-{number}"),
                "input": "hello",
                "client_capabilities": capabilities,
            })
            .to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn durable_retry_matches_client_capabilities_and_bypasses_current_capacity() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "request-fingerprint";
    persist_session(&store, session).unwrap();
    let app = router(ServerState::try_with_storage(store.clone()).unwrap());
    let first = submit_with_capabilities(session, 1, &["events"]);
    assert_eq!(
        app.clone().oneshot(first).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    for number in 2..=8 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, number))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    drop(app);
    let restarted = router(ServerState::try_with_storage(store.clone()).unwrap());
    let retry = submit_with_capabilities(session, 1, &["events"]);
    assert_eq!(
        restarted.clone().oneshot(retry).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        restarted
            .oneshot(submit_request(session, 1))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        store
            .read_events(session, 0, 32)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "TurnAccepted")
            .count(),
        8
    );
}

#[tokio::test]
async fn failed_persistence_does_not_admit_a_turn_or_consume_its_id() {
    let store = SqliteStore::open_in_memory().unwrap();
    let state = ServerState::with_storage(store.clone());
    let session = "durable-session";
    state.app.lock().unwrap().create_session(session.into());
    let app = router(state.clone());

    let response = app
        .clone()
        .oneshot(submit_request(session, 1))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        state
            .app
            .lock()
            .unwrap()
            .session(&session.into())
            .unwrap()
            .active_turn()
            .is_none()
    );

    persist_session(&store, session).unwrap();
    let response = app.oneshot(submit_request(session, 2)).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["turn_id"], "durable-session-turn-1");
}

#[tokio::test]
async fn queued_turn_and_its_idempotent_retry_report_admitted() {
    let state = ServerState::default();
    state
        .app
        .lock()
        .unwrap()
        .create_session("queued-session".into());
    let app = router(state);
    assert_eq!(
        app.clone()
            .oneshot(submit_request("queued-session", 1))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED,
    );
    for retry in [false, true] {
        if retry {
            let cancel = Request::builder().method("POST").uri("/api/v1/turns/queued-session-turn-1/cancel")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"request_id":"cancel","idempotency_key":"cancel","reason":"test","state_version":2}"#)).unwrap();
            assert_eq!(
                app.clone().oneshot(cancel).await.unwrap().status(),
                StatusCode::ACCEPTED
            );
        }
        let response = app
            .clone()
            .oneshot(submit_request("queued-session", 2))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(view["turn_id"], "queued-session-turn-2");
        assert_eq!(view["state"], "Admitted");
        assert_eq!(view["state_version"], 1);
    }
}

#[tokio::test]
async fn durable_duplicate_cannot_start_another_turn_when_memory_is_empty() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "restart-session";
    persist_session(&store, session).unwrap();
    let first = ServerState::with_storage(store.clone());
    first.app.lock().unwrap().create_session(session.into());
    assert_eq!(
        router(first)
            .oneshot(submit_request(session, 1))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED,
    );
    let second = ServerState::with_storage(store);
    second.app.lock().unwrap().create_session(session.into());
    let response = router(second.clone())
        .oneshot(submit_request(session, 1))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["turn_id"], "restart-session-turn-1");
    assert_eq!(view["state"], "Running");
    assert!(
        second
            .app
            .lock()
            .unwrap()
            .session(&session.into())
            .unwrap()
            .active_turn()
            .is_none()
    );
}

#[tokio::test]
async fn durable_queue_limit_is_reported_as_queue_full() {
    let store = SqliteStore::open_in_memory()
        .unwrap()
        .with_queue_limit(3)
        .unwrap();
    let session = "full-session";
    persist_session(&store, session).unwrap();
    for number in 0..3 {
        let key = format!("previous-{number}");
        store
            .admit_queue_entry(session, &key, &key, &key, "input", "runtime-now")
            .unwrap();
    }
    let state = ServerState::with_storage(store);
    state.app.lock().unwrap().create_session(session.into());
    let response = router(state)
        .oneshot(submit_request(session, 1))
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(view["code"], "queue_full");
    assert_eq!(view["details"]["queue_capacity"], "3");
    assert_eq!(view["retryable"], true);
}

#[tokio::test]
async fn committed_admission_appends_one_fact_and_triggers_threshold_snapshot() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "snapshot-session";
    persist_session(&store, session).unwrap();
    for number in 1..100 {
        store
            .append_event(
                &format!("evt-{number}"),
                session,
                None,
                "message.saved",
                1,
                None,
                "digest",
                None,
                "runtime-now",
            )
            .unwrap();
    }
    let state = ServerState::with_storage(store.clone());
    state.app.lock().unwrap().create_session(session.into());
    let app = router(state);
    for _ in 0..2 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, 1))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    let events = store.read_events(session, 99, 10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "TurnAccepted");
    assert_eq!(
        events[0].turn_id.as_deref(),
        Some("snapshot-session-turn-1")
    );
    assert_eq!(
        store
            .latest_snapshot(session)
            .unwrap()
            .unwrap()
            .last_sequence,
        100
    );
}

#[tokio::test]
async fn session_ids_must_round_trip_in_an_event_cursor() {
    let app = router(ServerState::default());
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"session_id":"bad:session"}"#))
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn full_session_creation_replays_its_original_receipt_after_restart() {
    let store = SqliteStore::open_in_memory().unwrap();
    let first = router(ServerState::try_with_storage(store.clone()).unwrap());
    let create =
        |title| {
            Request::builder().method("POST").uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({
            "request_id": "create-1", "idempotency_key": "same-create",
            "workspace_id": "workspace-local", "title": title, "config_profile": "default"
        }).to_string())).unwrap()
        };
    let initial = first.clone().oneshot(create("original")).await.unwrap();
    assert_eq!(initial.status(), StatusCode::CREATED);
    let initial_body = to_bytes(initial.into_body(), 4096).await.unwrap();
    assert_eq!(
        first.oneshot(create("original")).await.unwrap().status(),
        StatusCode::CREATED
    );
    let restarted = router(ServerState::try_with_storage(store.clone()).unwrap());
    let replay = restarted.clone().oneshot(create("original")).await.unwrap();
    assert_eq!(replay.status(), StatusCode::CREATED);
    assert_eq!(
        to_bytes(replay.into_body(), 4096).await.unwrap(),
        initial_body
    );
    assert_eq!(
        restarted.oneshot(create("changed")).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(store.list_session_ids().unwrap(), vec!["session-create-1"]);
}

#[tokio::test]
async fn snapshot_with_configured_bearer_requires_authentication() {
    let state = ServerState::with_auth_token("secret");
    state.app.lock().unwrap().create_session("protected".into());
    let app = router(state);
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("Bearer secret"), StatusCode::OK),
    ] {
        let mut request = Request::builder().uri("/api/v1/sessions/protected/snapshot");
        if let Some(token) = token {
            request = request.header("authorization", token);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn snapshot_endpoint_falls_back_to_the_previous_verified_snapshot() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "fallback-session";
    persist_session(&store, session).unwrap();
    store
        .capture_snapshot(
            session,
            "valid",
            "v1",
            codeagent_plugin_session_management::storage::SnapshotTrigger::Backup,
            "2026-11-22T00:00:00Z",
        )
        .unwrap()
        .unwrap();
    store
        .append_event(
            "new-fact",
            session,
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .save_snapshot(
            "corrupt",
            session,
            1,
            "{}",
            "codeagent.sqlite.session.v1:sha256:bad",
            "v1",
            "2026-11-22T00:00:01Z",
        )
        .unwrap();
    let app = router(ServerState::with_storage(store));
    let request = Request::builder()
        .uri(format!("/api/v1/sessions/{session}/snapshot"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["snapshot_id"], "valid");
    assert_eq!(view["last_sequence"], 0);
}
