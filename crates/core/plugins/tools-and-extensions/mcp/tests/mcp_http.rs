//! 通过真实插件路由验证 MCP 管理接口的身份边界、读写语义和错误码。

mod support;

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::Response,
};
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_mcp::{McpConfig, McpPlugin};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::{num::NonZeroUsize, sync::Arc};
use tempfile::TempDir;
use tokio::runtime::Handle;
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    router: Router,
    _directory: TempDir,
}

async fn mount_tools(runtime: &Runtime) {
    let authority = Arc::new(tool_execution_contracts::ToolAuthority::new());
    let limit = |value| NonZeroUsize::new(value).expect("nonzero limit");
    let limits = OperationRecordLimits {
        max_operations: limit(256),
        max_active: limit(128),
        max_marks: limit(32),
        max_query: limit(256),
        max_storage_bytes: limit(4 * 1024 * 1024),
    };
    let recorder = OperationRecordsHost::new(limits).unwrap().recorder();
    let host = ToolRuntimeHost::new(
        Arc::clone(&authority),
        ToolRuntimeLimits::default(),
        Handle::current(),
        recorder,
    )
    .unwrap();
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, Arc::new(host)).unwrap())
        .await
        .unwrap();
}

/// 启动真实 HTTP 服务、工具运行时和 MCP 插件，返回只包含插件路由的路由器。
async fn start() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(Handle::current());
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
    mount_tools(&runtime).await;
    let plugin = context
        .plugin(
            McpPlugin,
            McpConfig::new(
                directory.path(),
                Arc::new(support::stdio_server::TestLauncher),
            ),
        )
        .await
        .expect("MCP plugin");
    plugin.ready().await.expect("MCP plugin ready");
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

fn config_body(name: &str) -> Value {
    json!({
        "source": "config",
        "name": name,
        "config": support::stdio_server::server_config(),
    })
}

#[tokio::test]
async fn routes_require_an_authenticated_identity() {
    let fixture = start().await;

    let (status, body) = request(&fixture.router, Method::GET, "/api/v2/mcp", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["error_code"], "auth.invalid_request");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/mcp",
        None,
        Some(config_body("demo")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["error_code"], "auth.invalid_request");

    let (status, body) = request(
        &fixture.router,
        Method::DELETE,
        "/api/v2/mcp/demo",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["error_code"], "auth.invalid_request");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp/kill",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["error_code"], "auth.invalid_request");
}

#[tokio::test]
async fn the_launcher_reads_and_manages_servers() {
    let fixture = start().await;

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/mcp",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(listed.as_object().is_some(), "{listed}");

    let (status, added) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/mcp",
        Some(RequestPrincipal::Launcher),
        Some(config_body("demo")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["success"], true);
    assert_eq!(added["isExist"], false);
    assert_eq!(added["name"], "demo");
    assert_eq!(
        added["config"]["env"][support::stdio_server::SERVER_ENV],
        "***",
        "environment values are masked: {added}"
    );

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/mcp",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(listed["demo"].is_object(), "{listed}");

    let (status, connected) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/mcp/demo/connect",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    assert!(connected.is_boolean(), "{connected}");

    let (status, disconnected) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp/demo/disconnect",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disconnected}");
    assert_eq!(disconnected["name"], "demo");

    let (status, killed) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp/kill",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{killed}");
    assert_eq!(killed["success"], true);
    assert!(killed["killed"].is_number(), "{killed}");

    let (status, removed) = request(
        &fixture.router,
        Method::DELETE,
        "/api/v2/mcp/demo",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["deleted"], true);
}

/// 问题 #141：已有同名服务器而不允许覆盖时返回 409，错误码是 `mcp.already_exists`，
/// 说明文字指出 `isOverWrite` 为 false。
#[tokio::test]
async fn adding_the_same_name_without_overwrite_reports_already_exists() {
    let fixture = start().await;
    let (status, added) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp",
        Some(RequestPrincipal::Launcher),
        Some(config_body("demo")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");

    let mut again = config_body("demo");
    again["isOverWrite"] = json!(false);
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp",
        Some(RequestPrincipal::Launcher),
        Some(again),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "conflict", "{body}");
    assert_eq!(body["error"]["error_code"], "mcp.already_exists", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists and isOverWrite is false"),
        "{body}"
    );
}

#[tokio::test]
async fn device_tokens_read_and_write_with_the_old_semantics() {
    let fixture = start().await;

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/mcp",
        Some(device()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");

    // 旧语义允许带 write 作用域的设备令牌执行写操作；作用域本身由宿主中间件校验。
    let (status, added) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp",
        Some(device()),
        Some(config_body("device-demo")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["success"], true);

    let (status, removed) = request(
        &fixture.router,
        Method::DELETE,
        "/api/v1/mcp/device-demo",
        Some(device()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["deleted"], true);
}

#[tokio::test]
async fn add_reports_discriminator_and_branch_specific_missing_fields() {
    let fixture = start().await;
    let mut errors = Vec::new();
    for payload in [
        json!({}),
        json!({"source":"invalid"}),
        json!({"source":"market"}),
        json!({"source":"config"}),
    ] {
        let (status, body) = request(
            &fixture.router,
            Method::POST,
            "/api/v1/mcp",
            Some(RequestPrincipal::Launcher),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_request");
        errors.push(body["error"].clone());
    }
    assert_eq!(errors[0], errors[1]);
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .contains("Invalid discriminator value")
    );
    assert_eq!(
        errors[0]["details"]["validation_errors"][0]["path"][0],
        "source"
    );
    assert_ne!(errors[2]["message"], errors[3]["message"]);
    assert_eq!(
        errors[2]["details"]["validation_errors"][0]["path"][0],
        "mcpId"
    );
    assert_eq!(
        errors[3]["details"]["validation_errors"][0]["path"][0],
        "name"
    );
    assert_eq!(
        errors[3]["details"]["validation_errors"][1]["path"][0],
        "config"
    );
}

#[tokio::test]
async fn error_responses_keep_their_status_and_code() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/mcp?workspace=w",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/mcp",
        Some(RequestPrincipal::Launcher),
        Some(json!({"source": "market", "mcpId": "example"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "unsupported_feature");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/mcp/missing/connect",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(body["error"]["error_code"], "mcp.not_found");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not found")
    );

    let (status, body) = request(
        &fixture.router,
        Method::DELETE,
        "/api/v2/mcp/missing",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(body["error"]["error_code"], "mcp.not_found");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not found")
    );

    // 没有匹配的问询不是请求错误：成功标志为假，状态码仍是 200。
    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/mcp/missing/elicitation/reply",
        Some(RequestPrincipal::Launcher),
        Some(json!({"action": "accept", "content": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], false);
    assert!(body["message"].is_string(), "{body}");
}
