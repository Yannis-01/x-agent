use super::*;
use crate::tests::sse_bus_support as support;
use axum::{body::Body, http::Request};
use serde_json::Value;
use tower::ServiceExt;

fn workspace(name: &str) -> String {
    std::env::temp_dir()
        .join(format!("sse-http-{name}"))
        .to_string_lossy()
        .into_owned()
}

fn query(workspace: &str) -> String {
    form_urlencoded::Serializer::new(String::new())
        .append_pair("workspace", workspace)
        .finish()
}

#[tokio::test]
async fn device_read_cannot_open_global_stream_and_revocation_closes_workspace_stream() {
    use crate::device_credentials::{TokenScope, create_credentials};
    use futures_util::StreamExt;
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    let devices = create_credentials(store).unwrap();
    devices
        .register_device("sse-reader", "local-user", "fixture")
        .unwrap();
    let token = devices
        .issue_token(
            "sse-reader",
            &[TokenScope::Read],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    let bearer = format!("Bearer {}", token.expose_secret());
    let mut state = ServerState::default();
    state.auth_token = Some("launcher".into());
    state.devices = Some(devices.clone());
    let _runtime = support::mount(&mut state).await;
    let bus = state.sse_event_bus().unwrap();
    let (_host, app) = support::router(state).await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v2/global/event")
                .header("authorization", &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let mut body = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&workspace("auth"))),
        None,
        Some(&bearer),
    )
    .await;
    support::next_event(&mut body, "server.connected").await;
    assert_eq!(bus.observation().active_streams, 1);
    assert!(devices.revoke_token(&token.token_id).unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while body.next().await.is_some() {}
    })
    .await
    .unwrap();
    drop(body);
    assert_eq!(bus.observation().active_streams, 0);
}

#[tokio::test]
async fn connection_limit_rejects_new_stream_and_releases_capacity() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let bus = state.sse_event_bus().unwrap();
    let mut registrations: Vec<_> = (0..256)
        .map(|_| bus.stream_registration().unwrap())
        .collect();
    let (_host, app) = support::router(state).await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/event?{}", query(&workspace("limit"))))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    registrations.pop();
    let body = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&workspace("limit"))),
        None,
        None,
    )
    .await;
    assert_eq!(bus.observation().active_streams, 256);
    drop(body);
    drop(registrations);
    assert_eq!(bus.observation().active_streams, 0);
}

#[tokio::test]
async fn endpoints_reject_ambiguous_routing_and_missing_workspace() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let (_host, app) = support::router(state).await;
    for path in [
        "/api/v2/event",
        "/api/v1/event?directory=relative",
        "/api/v1/event?workspace=C:/work&directory=C:/work",
        "/api/v2/event?workspace=C:/work&directory=C:/other",
        "/api/v2/event?directory=C:/work&session_id=old",
        "/api/v2/global/event?directory=C:/work",
        "/api/v2/event/snapshot?directory=C:/work",
        "/api/v2/event?workspace=relative",
        "/api/v2/global/event?session_id=old",
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn instance_and_global_views_replay_identical_events_with_distinct_cursors() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let bus = state.sse_event_bus().unwrap();
    let scopes = state.event_scopes.clone().unwrap();
    let origin = workspace("one");
    let binding = scopes.0.bind_session("native-session", &origin, 1).unwrap();
    let other = scopes
        .0
        .bind_session("other-session", &workspace("two"), 1)
        .unwrap();
    let key = core_runtime_services::event_scopes::normalize_workspace(&origin).unwrap();
    let journal = bus.journal();
    let instance_cursor = journal.cursor(&EventView::workspace(key.clone()), 0);
    let global_cursor = journal.cursor(&EventView::global(None), 0);
    for (index, binding) in [(1, &binding), (2, &other), (3, &binding)] {
        binding
            .publish(
                format!("delta-{index}"),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                "message.part.delta".into(),
                serde_json::json!({"text": index.to_string()}),
            )
            .await
            .unwrap();
    }
    let (_host, app) = support::router(state).await;
    let mut instance = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&origin)),
        Some(&instance_cursor),
        None,
    )
    .await;
    let mut global = support::open(&app, "/api/v2/global/event", Some(&global_cursor), None).await;
    support::next_event(&mut instance, "server.connected").await;
    support::next_event(&mut global, "server.connected").await;
    let (instance_position, first) = support::next_event(&mut instance, "message.part.delta").await;
    let (global_position, wrapped) = support::next_event(&mut global, "message.part.delta").await;
    assert_eq!(wrapped["workspace"], key);
    assert!(wrapped.get("directory").is_none());
    assert_eq!(wrapped["payload"], first);
    assert_ne!(instance_position, global_position);
    assert_ne!(first["id"].as_str(), instance_position.as_deref());
    assert_eq!(first["properties"]["sessionID"], "native-session");
    for version in ["v1", "v2"] {
        let alias = form_urlencoded::Serializer::new(String::new())
            .append_pair("directory", &origin)
            .finish();
        let mut alias_stream = support::open(
            &app,
            &format!("/api/{version}/event?{alias}"),
            Some(&instance_cursor),
            None,
        )
        .await;
        let (_, connected) = support::next_event(&mut alias_stream, "server.connected").await;
        assert_eq!(connected["workspace"], key);
        let (alias_position, alias_event) =
            support::next_event(&mut alias_stream, "message.part.delta").await;
        assert_eq!(alias_event, first);
        assert_eq!(alias_position, instance_position);
    }
    let (_, last) = support::next_event(&mut instance, "message.part.delta").await;
    assert_eq!(last["properties"]["text"], "3");
    let (_, checkpoint) = support::next_event(&mut instance, "server.checkpoint").await;
    assert_eq!(checkpoint["replayComplete"], true);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/event?{}", query(&origin)))
                .header("last-event-id", global_cursor)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let problem: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(problem["code"], "event_cursor_mismatch");
}
