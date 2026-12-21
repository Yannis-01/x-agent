//! 通过真实 HTTP 路由验证浏览器认证与连接的身份边界和一次性语义。

#[path = "support/browser.rs"]
mod browser_support;

use axum::{
    Json, Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
use codeagent_plugin_identity_and_credentials::create_credentials;
use codeagent_plugin_sdk_integration::plugin::browser::{
    BrowserConnection, BrowserIssueSource, BrowserRoutesConfig, BrowserRoutesPlugin,
    BrowserStreamHandler, PROTOCOL,
};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility};
use core_runtime_services::http_server::RequestPrincipal;
use identity_and_credentials_contracts::identity::{MAX_TOKEN_TTL, TokenScope};
use identity_and_credentials_contracts::services::DeviceCredentials;
use serde_json::{Value, json};
use std::{convert::Infallible, io, sync::Arc};
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    router: Router,
    credentials: DeviceCredentials,
    origin: String,
}

struct CredentialsPlugin;

impl Plugin for CredentialsPlugin {
    type Config = DeviceCredentials;
    type Input = DeviceCredentials;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.browser-credentials"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, credentials: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(credentials.clone()))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

struct SessionPlugin;

impl Plugin for SessionPlugin {
    type Config = Arc<SessionService>;
    type Input = Arc<SessionService>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.browser-session"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, sessions: &Self::Input) -> io::Result<()> {
        ctx.provide(sessions.clone())
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

/// 启动真实 HTTP 服务、内存凭据库、会话替身与浏览器路由。
async fn start() -> Fixture {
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

    let credentials =
        create_credentials(browser_support::MemoryStore::default()).expect("device credentials");
    context
        .plugin(CredentialsPlugin, credentials.clone())
        .await
        .expect("credentials plugin")
        .ready()
        .await
        .expect("credentials ready");

    let sessions = browser_support::FakeSessionApi::default();
    sessions.sessions.lock().unwrap().insert("session".into());
    context
        .plugin(
            SessionPlugin,
            Arc::new(SessionService {
                api: Box::new(sessions),
            }),
        )
        .await
        .expect("session plugin")
        .ready()
        .await
        .expect("session ready");

    let address = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .local_addr()
        .expect("bound address");
    let origin = format!("http://{address}");
    let stream: BrowserStreamHandler = Arc::new(|request| {
        Box::pin(async move {
            let owner = request
                .extensions()
                .get::<BrowserConnection>()
                .map(|connection| connection.owner.clone())
                .unwrap_or_default();
            (StatusCode::OK, Json(json!({ "owner": owner }))).into_response()
        })
    });
    context
        .plugin(
            BrowserRoutesPlugin,
            BrowserRoutesConfig {
                stream,
                websocket: true,
            },
        )
        .await
        .expect("browser routes plugin")
        .ready()
        .await
        .expect("browser routes ready");

    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Fixture {
        _runtime: runtime,
        router,
        credentials,
        origin,
    }
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, String)],
    body: Option<Value>,
    configure: impl FnOnce(&mut Request),
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let mut request = builder.body(body).expect("valid request");
    configure(&mut request);
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn missing_credentials_are_rejected() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/auth/browser/redeem",
        &[("origin", fixture.origin.clone())],
        Some(json!({
            "device_id": "unknown-device",
            "nonce": "0".repeat(64),
        })),
        |_| {},
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");

    fixture
        .credentials
        .register_device("desktop", "local-user", "keychain:test")
        .unwrap();
    let token = fixture
        .credentials
        .issue_token("desktop", &[TokenScope::Read], MAX_TOKEN_TTL)
        .unwrap();
    let proof = fixture
        .credentials
        .browser_csrf_proof(token.expose_secret());
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/sessions/session/events/ws-ticket",
        &[
            ("origin", fixture.origin.clone()),
            ("authorization", format!("Bearer {}", token.expose_secret())),
            ("x-codeagent-csrf", proof.clone()),
        ],
        Some(json!({})),
        |_| {},
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn launcher_and_device_tokens_issue_codes_and_redeem_once() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/auth/browser/issue",
        &[],
        Some(json!({})),
        |request| {
            request
                .extensions_mut()
                .insert(BrowserIssueSource::Launcher);
        },
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["origin"], fixture.origin);
    let device_id = body["device_id"].as_str().unwrap().to_owned();
    let nonce = body["nonce"].as_str().unwrap().to_owned();

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/auth/browser/redeem",
        &[("origin", fixture.origin.clone())],
        Some(json!({ "device_id": device_id, "nonce": nonce })),
        |_| {},
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["token"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
    );
    assert!(
        body["csrf_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
    );

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/auth/browser/redeem",
        &[("origin", fixture.origin.clone())],
        Some(json!({ "device_id": device_id, "nonce": nonce })),
        |_| {},
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");

    fixture
        .credentials
        .register_device("desktop", "local-user", "keychain:test")
        .unwrap();
    let bootstrap = fixture
        .credentials
        .issue_token(
            "desktop",
            &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
            MAX_TOKEN_TTL,
        )
        .unwrap();
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/auth/browser/issue",
        &[(
            "authorization",
            format!("Bearer {}", bootstrap.expose_secret()),
        )],
        Some(json!({})),
        |request| {
            request
                .extensions_mut()
                .insert(BrowserIssueSource::Bootstrap);
        },
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["device_id"], "desktop");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/auth/browser/issue",
        &[("origin", fixture.origin.clone())],
        Some(json!({})),
        |request| {
            request
                .extensions_mut()
                .insert(BrowserIssueSource::Launcher);
        },
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["error_code"], "permission_denied");
}

#[tokio::test]
async fn device_ticket_opens_the_browser_socket_once() {
    let fixture = start().await;
    fixture
        .credentials
        .register_device("desktop", "local-user", "keychain:test")
        .unwrap();
    let token = fixture
        .credentials
        .issue_token("desktop", &[TokenScope::Read], MAX_TOKEN_TTL)
        .unwrap();
    let proof = fixture
        .credentials
        .browser_csrf_proof(token.expose_secret());

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/sessions/session/events/ws-ticket",
        &[
            ("origin", fixture.origin.clone()),
            ("authorization", format!("Bearer {}", token.expose_secret())),
            ("x-codeagent-csrf", proof.clone()),
        ],
        Some(json!({})),
        |request| {
            request.extensions_mut().insert(RequestPrincipal::Device {
                owner_id: "local-user".to_owned(),
            });
        },
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ticket = body["ticket"].as_str().unwrap().to_owned();

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/sessions/session/events/browser-ws",
        &[
            ("origin", fixture.origin.clone()),
            (
                "sec-websocket-protocol",
                format!("{PROTOCOL}, ticket.{ticket}"),
            ),
        ],
        None,
        |_| {},
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["owner"], "local-user");

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/sessions/session/events/browser-ws",
        &[
            ("origin", fixture.origin.clone()),
            (
                "sec-websocket-protocol",
                format!("{PROTOCOL}, ticket.{ticket}"),
            ),
        ],
        None,
        |_| {},
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/sessions/session/events/ws-ticket",
        &[
            ("origin", fixture.origin.clone()),
            ("authorization", format!("Bearer {}", token.expose_secret())),
            ("x-codeagent-csrf", proof.clone()),
        ],
        Some(json!({})),
        |request| {
            request.extensions_mut().insert(RequestPrincipal::Launcher);
        },
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/sessions/unknown/events/ws-ticket",
        &[
            ("origin", fixture.origin.clone()),
            ("authorization", format!("Bearer {}", token.expose_secret())),
            ("x-codeagent-csrf", proof),
        ],
        Some(json!({})),
        |request| {
            request.extensions_mut().insert(RequestPrincipal::Device {
                owner_id: "local-user".to_owned(),
            });
        },
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "not_found");
}
