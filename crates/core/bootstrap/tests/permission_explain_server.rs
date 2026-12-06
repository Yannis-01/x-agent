//! 完整启动服务端验证审批风险解释接口：解释功能在配置里打开、模型在审批插件启动后才挂载时，接口由解释服务应答。
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use core_contracts::ModelRef;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    time::timeout,
};

const AUTH: &str = "local-permission-explain-server-test";
const SESSION: &str = "2b3c4d5e-6f7a-8b9c-0d1e-2f3a4b5c6d7e";
const DEADLINE: Duration = Duration::from_secs(20);

/// 本机的假模型服务：记下每个请求，回复一句话。解释接口对存在的请求会调用它。
#[derive(Clone, Default)]
struct Upstream {
    requests: Arc<Mutex<Vec<String>>>,
}

async fn complete(
    State(upstream): State<Upstream>,
    _: HeaderMap,
    Json(request): Json<Value>,
) -> Json<Value> {
    upstream.requests.lock().unwrap().push(request.to_string());
    Json(json!({
        "choices": [{"message": {"role": "assistant", "content": "ack"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
}

async fn start_upstream() -> (SocketAddr, Upstream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = Upstream::default();
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, upstream)
}

/// 发送一次请求；`body` 为 `None` 时不带请求体。返回状态码和 JSON 正文。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            body.map_or(0, str::len),
            body.unwrap_or_default()
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8(response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = serde_json::from_str(body).unwrap_or(Value::Null);
        (status, body)
    })
    .await
    .unwrap()
}

/// 通过 SDK 接口建立会话；服务尚未就绪时重试。
async fn create_session(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let body = json!({"sessionId": SESSION}).to_string();
            let (status, _) = request(address, "POST", "/api/v1/session", Some(&body)).await;
            if status == 200 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the server did not accept a session");
}

/// 已启动的服务端。
struct Running {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

/// 启动服务端：解释功能在配置文件里打开，模型通过启动参数配置。
async fn start(directory: &std::path::Path, upstream: SocketAddr) -> Running {
    let config_dir = directory.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("settings.json"),
        r#"{"permissions":{"permissionExplainerEnabled":true}}"#,
    )
    .unwrap();
    // SAFETY: 本测试文件独占一个进程，在启动服务端之前设置配置目录。
    unsafe { std::env::set_var("CODEAGENT3_CONFIG_DIR", &config_dir) };

    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    // 配置文件里的模型地址只接受 HTTPS，测试没有证书，所以模型通过启动参数传入。
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: "first".into(),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [(
                "model-a".into(),
                LoopbackModelProvider::new(upstream, "model-a", Some("key-a")).unwrap(),
            )]
            .into(),
        }]
        .into(),
    };
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    Running {
        address,
        stop,
        server,
    }
}

async fn stop(running: Running) {
    let _ = running.stop.send(());
    timeout(DEADLINE, running.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// SDV for the explain route on a fully started server.
/// # Brief
/// With the feature enabled in the settings file and the model mounted after the approval plugin
/// started, `GET /api/v2/permission/{requestID}/explain` is answered by the explainer: an unknown
/// request yields the SDK failure result without calling the model, and the v1 prefix has no such
/// route.
#[tokio::test]
async fn sdv_explain_route_answers_on_a_started_server() {
    let directory = tempfile::tempdir().unwrap();
    let (upstream_address, upstream) = start_upstream().await;
    let running = start(directory.path(), upstream_address).await;
    create_session(running.address).await;
    let address = running.address;

    // 模型在审批插件启动之后才挂载，解释服务仍然可用：接口返回 SDK 的结果，而不是服务不可用。
    let (status, body) = request(address, "GET", "/api/v2/permission/missing/explain", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], false, "{body}");
    assert!(body.get("explanation").is_none(), "{body}");
    assert!(body["error"].is_string(), "{body}");

    // 请求不存在时不会调用模型。
    assert!(
        upstream.requests.lock().unwrap().is_empty(),
        "the model was called for an unknown request"
    );

    // SDK 只在 v2 定义了这个接口。
    let (status, body) = request(address, "GET", "/api/v1/permission/missing/explain", None).await;
    assert_eq!(status, 404, "{body}");

    stop(running).await;
}
