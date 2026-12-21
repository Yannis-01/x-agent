//! 通过真实插件路由验证通知接口的身份边界、写语义和退役回退。

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
    response::Response,
};
use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
use codeagent_plugin_sdk_integration::notifications::{HTTP_ROUTES, NotificationPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberHandle, Runtime, ServiceVisibility};
use core_runtime_services::http_server::RequestPrincipal;
use sdk_integration_contracts::{
    InboxNotification, NotificationAckReceipt, NotificationInbox, NotificationStoreError,
    OwnerNotificationAck,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Default)]
struct Inbox {
    listed: Mutex<Vec<(String, Option<String>, u32)>>,
    acknowledged: Mutex<Vec<(String, Option<String>)>>,
}

impl NotificationInbox for Inbox {
    fn check_health(&self) -> Result<(), NotificationStoreError> {
        Ok(())
    }

    fn list(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError> {
        self.listed
            .lock()
            .unwrap()
            .push((owner.to_owned(), after.map(str::to_owned), limit));
        Ok(vec![InboxNotification {
            notification_id: "n1".into(),
            event_id: "e1".into(),
            session_id: None,
            turn_id: None,
            category: "test".into(),
            state: "pending".into(),
            occurred_at: "2026-01-01T00:00:00Z".into(),
            resource_version: 0,
            severity: "warning",
            title: "test notification",
            suggested_action: "review",
        }])
    }

    fn acknowledge(
        &self,
        command: OwnerNotificationAck<'_>,
    ) -> Result<NotificationAckReceipt, NotificationStoreError> {
        self.acknowledged.lock().unwrap().push((
            command.subject_id.to_owned(),
            command.device_id.map(str::to_owned),
        ));
        Ok(NotificationAckReceipt {
            notification_id: command.notification_id.to_owned(),
            event_id: command.event_id.to_owned(),
            state: "acknowledged",
            resource_version: command.resource_version,
            acknowledged_at: "2026-01-01T00:00:00Z".into(),
        })
    }
}

struct Fixture {
    _runtime: Runtime,
    router: Router,
    service: Arc<HttpServerService>,
    inbox: Arc<Inbox>,
    plugin: FiberHandle,
}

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

    let inbox = Arc::new(Inbox::default());
    let plugin = context
        .plugin(
            NotificationPlugin,
            inbox.clone() as Arc<dyn NotificationInbox>,
        )
        .await
        .expect("notification plugin");
    plugin.ready().await.expect("notification plugin ready");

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
        inbox,
        plugin,
    }
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    principal: Option<RequestPrincipal>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let mut request = builder.body(body).expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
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
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn acknowledgement() -> Value {
    json!({
        "event_id": "e1",
        "resource_version": 0,
        "request_id": "request-1",
        "idempotency_key": "key-1"
    })
}

#[tokio::test]
async fn missing_identity_is_rejected() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/notifications",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["message"], "Bearer token required");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/notifications/n1/acknowledge",
        None,
        Some(acknowledgement()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["message"], "Bearer token required");
}

#[tokio::test]
async fn the_launcher_lists_and_acknowledges_as_the_local_user() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/notifications",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["notifications"][0]["notification_id"], "n1");
    assert_eq!(body["next_after"], Value::Null);

    let listed = fixture.inbox.listed.lock().unwrap();
    assert_eq!(listed.as_slice(), [("local-user".to_owned(), None, 51)]);
    drop(listed);

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/notifications/n1/acknowledge",
        Some(RequestPrincipal::Launcher),
        Some(acknowledgement()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "acknowledged");
    assert_eq!(
        fixture.inbox.acknowledged.lock().unwrap().as_slice(),
        [("local-user".to_owned(), None)]
    );
}

#[tokio::test]
async fn device_tokens_use_their_owner_for_reads_and_writes() {
    let fixture = start().await;
    let principal = RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    };

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/notifications",
        Some(principal.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["notifications"][0]["notification_id"], "n1");

    let listed = fixture.inbox.listed.lock().unwrap();
    assert_eq!(listed.as_slice(), [("local-user".to_owned(), None, 51)]);
    drop(listed);

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/notifications/n1/acknowledge",
        Some(principal),
        Some(acknowledgement()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "acknowledged");
    assert_eq!(
        fixture.inbox.acknowledged.lock().unwrap().as_slice(),
        [("local-user".to_owned(), None)]
    );
}

#[tokio::test]
async fn invalid_pagination_keeps_the_validation_response() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/notifications?limit=0",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["error_code"], "validation");
    assert_eq!(body["error"]["message"], "invalid notification request");
}

#[tokio::test]
async fn retired_plugin_answers_the_declared_503() {
    let fixture = start().await;
    fixture
        .service
        .declare_routes(HTTP_ROUTES)
        .expect("declare notification routes");

    fixture
        .plugin
        .dispose()
        .await
        .expect("retire notification plugin");

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/notifications",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["error_code"], "unavailable");
    assert_eq!(body["error"]["message"], "notifications unavailable");
}
