//! 集成测试共享的 HTTP 架具：挂载插件并构造带/不带鉴别身份的请求应用。

use axum::{
    Router,
    extract::Request,
    body::{Body, to_bytes},
    response::Response,
};
use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
use cordis_plugin_sdk::{Plugin, Runtime};
use core_runtime_services::http_server::RequestPrincipal;
use tower::ServiceExt;

/// 挂载 perf 插件并返回可直接 oneshot 的应用（注入启动器身份，等价宿主鉴别后）。
pub(crate) async fn mounted_app(
    runtime: &Runtime,
    config: codeagent_plugin_perf_monitor::PerfConfig,
) -> Router {
    mounted_app_with_identity(runtime, config, true).await
}

/// 挂载 perf 插件；`authenticated = false` 时不注入身份（模拟未经鉴别直达处理器）。
pub(crate) async fn mounted_app_with_identity(
    runtime: &Runtime,
    config: codeagent_plugin_perf_monitor::PerfConfig,
    authenticated: bool,
) -> Router {
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    http.ready().await.unwrap();
    let service = context
        .get::<HttpServerService>()
        .unwrap()
        .trace(context.clone())
        .original()
        .clone();
    let plugin = context
        .plugin(codeagent_plugin_perf_monitor::PerfMonitorPlugin, config)
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    let app = service.0.clone().with_host_routes(Router::new()).unwrap();
    codeagent_plugin_http_server::middleware::apply(
        app,
        None,
        move |mut request: Request, next| async move {
            if authenticated {
                request.extensions_mut().insert(RequestPrincipal::Launcher);
            }
            next.run(request).await
        },
        |_, _| {},
    )
}

/// 发送一条请求并返回响应。
pub(crate) async fn send(app: Router, method: axum::http::Method, path: &str) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    app.oneshot(request).await.unwrap()
}

/// 读取 200 响应的 JSON 正文；状态码断言失败时打印正文。
pub(crate) async fn json(response: Response) -> serde_json::Value {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("the response body is readable");
    let value: serde_json::Value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("the response body is JSON")
    };
    assert_eq!(
        axum::http::StatusCode::OK,
        status,
        "the response is 200, body: {value}"
    );
    value
}
