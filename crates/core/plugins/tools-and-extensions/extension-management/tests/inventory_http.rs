//! 已安装插件清单经真实插件路由返回，身份语义与迁移前一致。

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::Response,
};
use codeagent_plugin_extension_management::{
    PluginInventoryPlugin, PluginInventorySource, TrustedKeyRing,
};
use codeagent_plugin_http_server::HttpServerPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    router: Router,
    _directory: tempfile::TempDir,
}

/// 启动真实 HTTP 服务与扩展管理插件，返回只包含插件路由的路由器。
async fn start(configured: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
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
    let inventory = configured
        .then(|| PluginInventorySource::open(directory.path(), TrustedKeyRing::default()).unwrap());
    let plugin = context
        .plugin(PluginInventoryPlugin, inventory)
        .await
        .expect("plugin inventory plugin");
    plugin.ready().await.expect("plugin inventory ready");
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
        _directory: directory,
    }
}

async fn request(router: &Router, principal: Option<RequestPrincipal>) -> (StatusCode, Response) {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/plugins")
        .body(Body::empty())
        .expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, response)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

#[tokio::test]
async fn inventory_route_requires_an_authenticated_identity() {
    let fixture = start(true).await;
    let (status, response) = request(&fixture.router, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer")
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    assert_eq!(
        body["error"]["error_code"], "auth.invalid_request",
        "{body}"
    );
}

#[tokio::test]
async fn launcher_and_device_read_the_same_inventory() {
    let fixture = start(true).await;

    let (status, response) = request(&fixture.router, Some(RequestPrincipal::Launcher)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let launcher = body_json(response).await;
    assert_eq!(
        launcher,
        json!({"configured": true, "verified": [], "rejected": []})
    );

    let (status, response) = request(&fixture.router, Some(device())).await;
    assert_eq!(status, StatusCode::OK);
    let device = body_json(response).await;
    assert_eq!(device, launcher, "device reads see the same inventory");
}

#[tokio::test]
async fn an_unconfigured_inventory_reports_an_empty_catalog() {
    let fixture = start(false).await;

    let (status, response) = request(&fixture.router, Some(RequestPrincipal::Launcher)).await;
    assert_eq!(status, StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(
        body,
        json!({"configured": false, "verified": [], "rejected": []})
    );
}
