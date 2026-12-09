//! Mount the production event bridge without a business database.

use crate::{ServerState, service::builtin_runtime::BuiltinRuntime};
use axum::{
    Router,
    body::{Body, BodyDataStream},
    http::{Request, StatusCode},
};
use futures_util::StreamExt;
use serde_json::Value;
use std::time::Duration;
use tokio::time::timeout;
use tower::ServiceExt;

const DEADLINE: Duration = Duration::from_secs(5);

pub(crate) async fn mount(state: &mut ServerState) -> BuiltinRuntime {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, core_runtime_services::event_scopes::EventScopesService>(
            crate::service::event_scopes::EventScopesPlugin,
            (),
        )
        .await
        .unwrap();
    let service = crate::mount_sse_event_bus(&mut runtime).await.unwrap();
    state.event_scopes = Some(
        runtime
            .service::<core_runtime_services::event_scopes::EventScopesService>()
            .unwrap(),
    );
    state.bind_sse_event_bus(service);
    runtime
}

pub(crate) async fn open(
    app: &Router,
    path: &str,
    cursor: Option<&str>,
    bearer: Option<&str>,
) -> BodyDataStream {
    let mut request = Request::builder().uri(path);
    if let Some(cursor) = cursor {
        request = request.header("last-event-id", cursor);
    }
    if let Some(bearer) = bearer {
        request = request.header("authorization", bearer);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    response.into_body().into_data_stream()
}

pub(crate) async fn next_event(
    body: &mut BodyDataStream,
    expected_type: &str,
) -> (Option<String>, Value) {
    timeout(DEADLINE, async {
        loop {
            let frame = body
                .next()
                .await
                .expect("SSE disconnected before receiving expected event")
                .unwrap();
            let frame = std::str::from_utf8(&frame).unwrap();
            let kind = frame.lines().find_map(|line| line.strip_prefix("event: "));
            let data = frame.lines().find_map(|line| line.strip_prefix("data: "));
            let value: Value = match data.and_then(|data| serde_json::from_str(data).ok()) {
                Some(value) => value,
                None => continue,
            };
            if kind == Some(expected_type)
                || kind == Some("message")
                    && (value["type"] == expected_type || value["payload"]["type"] == expected_type)
            {
                let cursor = frame.lines().find_map(|line| line.strip_prefix("id: "));
                let data = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .expect("SSE frame must contain the event payload");
                return (
                    cursor.map(str::to_owned),
                    serde_json::from_str(data).unwrap(),
                );
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("SSE did not deliver {expected_type}"))
}

/// Exercise event endpoints through their production HTTP plugin registration.
pub(crate) async fn router(state: ServerState) -> (impl Sized, Router) {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let host = ctx
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap())
                .unwrap(),
            (),
        )
        .await
        .unwrap();
    host.ready().await.unwrap();
    let adapter = ctx
        .plugin(
            crate::events::http_plugin::Plugin,
            crate::events::http_plugin::config(state.clone()),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let app = ctx
        .get::<core_runtime_services::http_server::HttpServerService>()
        .unwrap()
        .call(|service, _| service.0.clone().with_plugin_routes(crate::router(state)))
        .unwrap();
    ((runtime, host, adapter), app)
}
