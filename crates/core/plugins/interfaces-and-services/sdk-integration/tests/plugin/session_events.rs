//! 通过真实插件路由验证会话事件分页的身份边界、读取与退役回退。

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
use codeagent_plugin_sdk_integration::events::EventReadPlugin;
use codeagent_plugin_sdk_integration::plugin::event_http::{EventHttpConfig, EventHttpPlugin};
use codeagent_plugin_sdk_integration::plugin::session_events::{
    HTTP_ROUTES, QuarantineOutcome, SessionEventsConfig,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility};
use core_contracts::{EventRecord, VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader};
use core_runtime_services::http_server::RequestPrincipal;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

const SESSION: &str = "session";
const PATH: &str = "/api/v1/sessions/session/events";

struct Reader(&'static [&'static str]);

impl VerifiedEventReader for Reader {
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        Ok((session == SESSION).then_some(self.0.len() as i64))
    }

    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        Ok(session == SESSION && (1..=self.0.len() as i64).contains(&sequence))
    }

    fn read_verified_events(
        &self,
        session: &str,
        after_sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        if session != SESSION {
            return Ok(VerifiedEventPage::Page(Vec::new()));
        }
        Ok(VerifiedEventPage::Page(
            self.0
                .iter()
                .enumerate()
                .skip(after_sequence as usize)
                .take(limit)
                .map(|(index, id)| EventRecord {
                    event_id: (*id).into(),
                    session_id: SESSION.into(),
                    turn_id: None,
                    sequence: index as i64 + 1,
                    event_type: "SessionFixture".into(),
                    event_version: 1,
                    payload_json: Some("{}".into()),
                    payload_digest: "digest".into(),
                    payload_reference: None,
                    occurred_at: "2026-12-14T00:00:00Z".into(),
                })
                .collect(),
        ))
    }
}

fn unavailable() -> codeagent_plugin_sdk_integration::plugin::event_http::EventHttpHandler {
    Arc::new(|_| -> BoxFuture<'static, Response> {
        Box::pin(async { StatusCode::SERVICE_UNAVAILABLE.into_response() })
    })
}

struct Fixture {
    _runtime: Runtime,
    router: Router,
    service: Arc<HttpServerService>,
    plugin: cordis_plugin_sdk::FiberHandle,
}

async fn start() -> Fixture {
    start_with_events(&["event-1"]).await
}

async fn start_with_events(event_ids: &'static [&'static str]) -> Fixture {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");

    let reader = context
        .plugin(
            EventReadPlugin,
            Arc::new(Reader(event_ids)) as Arc<dyn VerifiedEventReader>,
        )
        .await
        .expect("event reader plugin");
    reader.ready().await.expect("event reader ready");

    let plugin = context
        .plugin(
            EventHttpPlugin,
            EventHttpConfig {
                instance: unavailable(),
                global: unavailable(),
                session_events: SessionEventsConfig {
                    quarantine: Arc::new(|_, _| QuarantineOutcome::NotAllowed),
                    context: None,
                },
            },
        )
        .await
        .expect("event HTTP plugin");
    plugin.ready().await.expect("event HTTP ready");

    let service = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published");
    let router = service.0.clone().with_plugin_routes(Router::new());
    Fixture {
        _runtime: runtime,
        router,
        service,
        plugin,
    }
}

async fn request(
    router: &Router,
    path: &str,
    principal: Option<RequestPrincipal>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    if principal.is_some() {
        builder = builder.extension(principal.expect("principal is present"));
    }
    let response = router
        .clone()
        .oneshot(builder.body(Body::empty()).expect("valid request"))
        .await
        .expect("route answers");
    let status = response.status();
    let authenticate = response
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, authenticate, body)
}

#[tokio::test]
async fn missing_identity_is_rejected() {
    let fixture = start().await;

    let (status, authenticate, body) = request(&fixture.router, PATH, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(authenticate.as_deref(), Some("Bearer"));
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["message"], "Bearer token required");
}

#[tokio::test]
async fn launcher_and_device_tokens_read_the_page() {
    let fixture = start().await;

    let (status, _, body) = request(&fixture.router, PATH, Some(RequestPrincipal::Launcher)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["session_id"], SESSION);
    assert_eq!(body["events"][0]["event_id"], "event-1");
    assert_eq!(body["events"][0]["sequence"], 1);
    assert_eq!(body["has_more"], false);

    let (status, _, body) = request(
        &fixture.router,
        PATH,
        Some(RequestPrincipal::Device {
            owner_id: "local-user".into(),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["events"][0]["event_id"], "event-1");
}

#[tokio::test]
async fn session_event_transport_reads_only_its_own_instance() {
    let first = start_with_events(&["first-instance"]).await;
    let second = start_with_events(&["second-instance"]).await;

    for (fixture, expected) in [(&first, "first-instance"), (&second, "second-instance")] {
        let (status, _, body) =
            request(&fixture.router, PATH, Some(RequestPrincipal::Launcher)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["events"].as_array().unwrap().len(), 1);
        assert_eq!(body["events"][0]["event_id"], expected);
    }
    first.plugin.dispose().await.unwrap();
    let (status, _, body) = request(&second.router, PATH, Some(RequestPrincipal::Launcher)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["events"][0]["event_id"], "second-instance");
}

#[tokio::test]
async fn unknown_session_is_not_found() {
    let fixture = start().await;

    let (status, _, body) = request(
        &fixture.router,
        "/api/v1/sessions/missing/events",
        Some(RequestPrincipal::Device {
            owner_id: "local-user".into(),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "not_found");
    assert_eq!(body["error"]["message"], "session not found");
}

#[tokio::test]
async fn retired_plugin_answers_the_declared_503() {
    let fixture = start().await;
    fixture
        .service
        .declare_routes(HTTP_ROUTES)
        .expect("declare session event routes");

    fixture
        .plugin
        .dispose()
        .await
        .expect("retire event HTTP plugin");

    let (status, _, body) = request(&fixture.router, PATH, Some(RequestPrincipal::Launcher)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["error_code"], "unavailable");
    assert_eq!(body["error"]["message"], "session events unavailable");
}

#[tokio::test]
async fn missing_event_reader_blocks_activation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin")
        .ready()
        .await
        .expect("HTTP server ready");

    let handle = context
        .plugin(
            EventHttpPlugin,
            EventHttpConfig {
                instance: unavailable(),
                global: unavailable(),
                session_events: SessionEventsConfig {
                    quarantine: Arc::new(|_, _| QuarantineOutcome::NotAllowed),
                    context: None,
                },
            },
        )
        .await
        .expect("the plugin handle is created");
    let snapshot = handle.ready().await.expect("the pending fiber settles");
    assert_ne!(snapshot.state, FiberState::Active, "{snapshot:?}");
}

#[tokio::test]
async fn session_pagination_resumes_after_the_returned_cursor() {
    let fixture = start_with_events(&["one", "two", "three"]).await;
    let caller = Some(RequestPrincipal::Launcher);
    let mut url = format!("{PATH}?limit=1");
    for (sequence, expected, more) in [(1, "one", true), (2, "two", true), (3, "three", false)] {
        let (status, _, page) = request(&fixture.router, &url, caller.clone()).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        assert_eq!(page["events"][0]["event_id"], expected);
        let cursor = page["next_cursor"].as_str().unwrap();
        assert_eq!(cursor, format!("session:{sequence}"));
        assert_eq!(page["has_more"], more);
        url = format!("{PATH}?cursor={cursor}&limit=1");
    }

    let (status, _, page) = request(&fixture.router, &url, caller.clone()).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["events"], serde_json::json!([]));
    assert!(page["next_cursor"].is_null());
    assert_eq!(page["has_more"], false);

    for cursor in ["other:2", "session:4", "session:-1", "malformed"] {
        let url = format!("{PATH}?cursor={cursor}");
        let (status, _, problem) = request(&fixture.router, &url, caller.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
        assert_eq!(problem["error"]["error_code"], "validation");
    }
}
