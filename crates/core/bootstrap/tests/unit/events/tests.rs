use super::*;
use codeagent_plugin_sdk_integration::plugin::session_events::QuarantineOutcome;
use context_management_contracts::services::EventReadService;
use cordis_plugin_sdk::ServiceVisibility;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_rs::{PreparedPlugin, Runtime};
use core_contracts::{EventRecord, VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::EventQuery;
use std::sync::Arc;

struct EmptyReader;

impl VerifiedEventReader for EmptyReader {
    fn event_head(&self, _: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        Ok(None)
    }

    fn event_position_exists(&self, _: &str, _: i64) -> Result<bool, VerifiedEventReadError> {
        Ok(false)
    }

    fn read_verified_events(
        &self,
        _: &str,
        _: i64,
        _: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        Ok(VerifiedEventPage::Page(Vec::new()))
    }
}

#[tokio::test]
async fn event_http_routes_follow_the_plugin_lifetime() {
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
    };
    use core_runtime_services::http_server::HttpServerService;
    use tower::ServiceExt;

    let runtime = Runtime::new(tokio::runtime::Handle::current());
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
    let reader = ctx
        .plugin(
            crate::events::EventReadPlugin,
            Arc::new(EmptyReader) as Arc<dyn VerifiedEventReader>,
        )
        .await
        .unwrap();
    reader.ready().await.unwrap();
    let adapter = ctx
        .plugin(
            http_plugin::Plugin,
            http_plugin::config(ServerState::default()),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let app = ctx
        .get::<HttpServerService>()
        .unwrap()
        .call(|service, _| service.0.clone().with_plugin_routes(Router::new()))
        .unwrap();
    for path in [
        "/api/v1/event",
        "/api/v1/global/event",
        "/api/v2/event",
        "/api/v2/global/event",
    ] {
        let request = || Request::builder().uri(path).body(Body::empty()).unwrap();
        // No bus is installed: reaching the handler returns unavailable, not missing route.
        assert_eq!(
            app.clone().oneshot(request()).await.unwrap().status(),
            if path.ends_with("/global/event") {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::BAD_REQUEST
            }
        );
    }
    let request = Request::builder()
        .uri("/api/v1/sessions/session/events")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let request = Request::builder()
        .uri("/api/v1/sessions/session/events")
        .extension(RequestPrincipal::Launcher)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    for version in [1, 2] {
        for query in ["", "?workspace=C:/work", "?directory=C:/work"] {
            let request = Request::builder()
                .uri(format!("/api/v{version}/event/snapshot{query}"))
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
    }
    adapter.dispose().await.unwrap();
    for path in [
        "/api/v1/event",
        "/api/v1/global/event",
        "/api/v2/event",
        "/api/v2/global/event",
    ] {
        let request = Request::builder().uri(path).body(Body::empty()).unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
    host.dispose().await.unwrap();
}

struct NativeFixture;

impl VerifiedEventReader for NativeFixture {
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        Ok((session == "s").then_some(8))
    }

    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        Ok(session == "s" && sequence == 7)
    }

    fn read_verified_events(
        &self,
        session: &str,
        sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        if (session, sequence, limit) != ("s", 7, 2) {
            return Err(VerifiedEventReadError::InvalidBounds);
        }
        Ok(VerifiedEventPage::Page(vec![EventRecord {
            event_id: "fixture-event".into(),
            session_id: session.into(),
            turn_id: None,
            sequence: 8,
            event_type: "FixtureFact".into(),
            event_version: 1,
            payload_json: Some("{}".into()),
            payload_digest: "fixture-digest".into(),
            payload_reference: None,
            occurred_at: "2026-11-24T00:00:00Z".into(),
        }]))
    }
}

#[tokio::test]
async fn verified_reader_uses_the_selected_native_backend_and_fails_closed_when_retired() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let prepared = PreparedPlugin::prepare(EventReadPlugin, Arc::new(NativeFixture)).unwrap();
    let fiber = ctx.spawn(prepared).await.unwrap();
    let service = ctx
        .reflect()
        .get::<EventReadService>(ServiceVisibility::Published)
        .expect("event reader lookup")
        .expect("event reader published");
    let reader = EventReader::open(
        service,
        None,
        "s",
        EventQuery {
            cursor: Some("s:7".into()),
            limit: Some(2),
        },
        None,
        &axum::http::Extensions::new(),
        Arc::new(|_, _| QuarantineOutcome::NotAllowed),
    )
    .await
    .unwrap();
    assert_eq!(
        reader
            .read_after(7, 2, &axum::http::Extensions::new())
            .await
            .unwrap()[0]
            .event_id,
        "fixture-event"
    );

    fiber.dispose().await.unwrap();
    assert!(matches!(
        reader
            .read_after(7, 2, &axum::http::Extensions::new())
            .await,
        Err(EventReadError::Storage)
    ));
}
