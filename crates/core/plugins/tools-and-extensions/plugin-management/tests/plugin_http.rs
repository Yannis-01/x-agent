//! 通过真实插件路由验证插件管理接口的身份边界与读写语义。

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::Response,
};
use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_plugin_management::{PluginConfig, PluginManagementPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    router: Router,
    _directory: tempfile::TempDir,
    marketplace: PathBuf,
}

fn write_marketplace(root: &Path) {
    let manifest = root.join(".cac-plugin/marketplace.json");
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(
        manifest,
        r#"{"name":"team","owner":{"name":"Test"},"plugins":[]}"#,
    )
    .unwrap();
}

/// 启动真实 HTTP 服务与插件管理插件，返回只包含插件路由的路由器。
async fn start() -> Fixture {
    start_with_settings(false).await
}

async fn start_with_settings(with_settings: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let marketplace = directory.path().join("team");
    write_marketplace(&marketplace);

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
    if with_settings {
        let home_dir = directory.path().join("user");
        let settings = context
            .plugin(
                SettingsPlugin,
                Some(SettingsPaths {
                    user_dir: home_dir.join(".cac"),
                    additional_dir: None,
                    home_dir,
                }),
            )
            .await
            .unwrap();
        settings.ready().await.unwrap();
    }
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let plugin = context
        .plugin(PluginManagementPlugin, config)
        .await
        .expect("plugin management plugin");
    plugin.ready().await.expect("plugin management ready");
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
        marketplace,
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
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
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

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

#[tokio::test]
async fn plugin_routes_require_an_authenticated_identity() {
    let fixture = start().await;

    let (status, body) = request(&fixture.router, Method::GET, "/api/v2/plugin", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/marketplaces",
        None,
        Some(json!({
            "source": fixture.marketplace.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn the_launcher_reads_and_writes_plugin_management() {
    let fixture = start().await;

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/plugin",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        listed.as_array().is_some_and(|plugins| !plugins.is_empty()),
        "{listed}"
    );

    let (status, added) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/marketplaces",
        Some(RequestPrincipal::Launcher),
        Some(json!({
            "source": fixture.marketplace.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["success"], true);
    assert_eq!(added["marketplaceName"], "team");

    let (status, marketplaces) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/marketplaces",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{marketplaces}");
    assert!(
        marketplaces["marketplaces"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["name"] == "team")),
        "{marketplaces}"
    );

    let (status, updated) = request(
        &fixture.router,
        Method::PATCH,
        "/api/v2/marketplaces/team/auto-update",
        Some(RequestPrincipal::Launcher),
        Some(json!({"autoUpdate": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["success"], true);
}

#[tokio::test]
async fn enabling_a_builtin_keeps_the_scope_and_empty_reverse_dependents() {
    for request_body in [
        json!({"pluginId":"gopls-lsp@builtin", "enabled":true}),
        json!({"pluginId":"gopls-lsp@builtin", "enabled":true,"directory":null}),
        json!({"pluginId":"gopls-lsp@builtin", "enabled":true,"scope":"project","workspace":"demo"}),
        json!({"pluginId":"gopls-lsp@builtin", "enabled":true,"scope":"legacy","workspace":null}),
    ] {
        let fixture = start_with_settings(true).await;
        let (status, body) = request(
            &fixture.router,
            Method::POST,
            "/api/v2/plugin/enable",
            Some(RequestPrincipal::Launcher),
            Some(request_body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({
                "success": true,
                "message": "gopls-lsp@builtin enabled at user scope",
                "pluginId": "gopls-lsp@builtin",
                "scope": "user",
                "reverseDependents": []
            })
        );
    }
}

#[tokio::test]
async fn device_tokens_can_read_but_cannot_write() {
    let fixture = start().await;

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/plugin",
        Some(device()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        listed.as_array().is_some_and(|plugins| !plugins.is_empty()),
        "{listed}"
    );

    let (status, marketplaces) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/marketplaces",
        Some(device()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{marketplaces}");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/marketplaces",
        Some(device()),
        Some(json!({
            "source": fixture.marketplace.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // 类别是 `forbidden`，具体原因与改动前的错误码一致，保存在 `error_code` 里。
    assert_eq!(body["error"]["code"], "forbidden");
    assert_eq!(body["error"]["error_code"], "auth.root_token_required");

    let (status, body) = request(
        &fixture.router,
        Method::PATCH,
        "/api/v2/marketplaces/team/auto-update",
        Some(device()),
        Some(json!({"autoUpdate": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // 类别是 `forbidden`，具体原因与改动前的错误码一致，保存在 `error_code` 里。
    assert_eq!(body["error"]["code"], "forbidden");
    assert_eq!(body["error"]["error_code"], "auth.root_token_required");
}

#[tokio::test]
async fn marketplace_failures_identify_the_domain() {
    let fixture = start().await;
    for (method, path, input, expected, reason) in [
        (
            Method::POST,
            "/api/v2/marketplaces",
            Some(json!({})),
            StatusCode::BAD_REQUEST,
            "marketplace.invalid_request",
        ),
        (
            Method::GET,
            "/api/v2/marketplaces/ghost",
            None,
            StatusCode::NOT_FOUND,
            "marketplace.not_found",
        ),
        (
            Method::GET,
            "/api/v2/marketplaces/ghost/plugins/missing",
            None,
            StatusCode::NOT_FOUND,
            "marketplace.not_found",
        ),
    ] {
        let (status, body) = request(
            &fixture.router,
            method,
            path,
            Some(RequestPrincipal::Launcher),
            input,
        )
        .await;
        assert_eq!(status, expected, "{path}: {body}");
        assert_eq!(body["error"]["error_code"], reason);
    }
}
