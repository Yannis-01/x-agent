//! 完整启动服务端验证审批风险解释接口：功能开关、鉴权、版本和不存在的审批请求。
//!
//! 真实审批请求上的解释成功与组件生命周期在审批插件的 `tests/plugin/permission_explanation.rs`
//! 中验证：那里用真实的审批服务创建请求，再通过真实解释组件调用模型。
use axum::{Router, routing::post};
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
const DEADLINE: Duration = Duration::from_secs(20);
const EXPLAIN: &str = "/api/v2/permission/missing/explain";

/// 配置目录通过进程环境变量传入，同一测试二进制内的用例串行执行。
static SERIAL: Mutex<()> = Mutex::new(());

/// 本机的模型服务：只记录请求，本文件的用例都不应该请求到它。
async fn start_upstream() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let recorded = recorded.clone();
            async move {
                recorded.lock().unwrap().push("model request".to_owned());
                "unexpected model request"
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, requests)
}

/// 发送一次请求；`auth` 为 `None` 时不带凭据。
async fn request(address: SocketAddr, path: &str, auth: Option<&str>) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let authorization = auth.map_or_else(String::new, |token| {
            format!("Authorization: Bearer {token}\r\n")
        });
        let message = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Connection: close\r\n\r\n"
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

/// 已启动的服务端。
struct Running {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

/// 启动服务端：`settings` 是配置文件的完整内容，模型指向可控的本机地址。
async fn start(directory: &std::path::Path, upstream: SocketAddr, settings: &str) -> Running {
    let config_dir = directory.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("settings.json"), settings).unwrap();
    // SAFETY: 本测试文件独占一个进程，且用例串行执行；在启动服务端之前设置配置目录。
    unsafe {
        std::env::remove_var("CODEAGENT3_SETTINGS_DIR");
        std::env::set_var("CODEAGENT3_CONFIG_DIR", &config_dir);
    }

    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    // 配置文件里的模型地址只接受 HTTPS，测试没有证书，所以模型通过启动参数传入。
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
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
/// With the feature enabled by default, an unknown request reports the fixed request_not_found
/// reason without calling the model. The v2 route requires the bearer token and the v1 prefix has
/// no such route.
#[tokio::test]
async fn sdv_server_explain_auth_and_version() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let directory = tempfile::tempdir().unwrap();
    let (upstream_address, requests) = start_upstream().await;
    let running = start(directory.path(), upstream_address, "{}").await;
    let address = running.address;

    let (status, body) = request(address, EXPLAIN, Some(AUTH)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!({"success": false, "error": "permission.explain.request_not_found"}),
        "{body}"
    );
    let (status, _) = request(address, EXPLAIN, None).await;
    assert_eq!(status, 401);
    let (status, _) = request(address, "/api/v1/permission/missing/explain", Some(AUTH)).await;
    assert_eq!(status, 404);
    assert!(requests.lock().unwrap().is_empty());
    stop(running).await;
}

/// SDV for the disabled feature switch on a started server.
/// # Brief
/// Only an explicit false switch at the top level leaves the feature off: the route reports the
/// fixed disabled reason and never calls the model.
#[tokio::test]
async fn sdv_server_explain_disabled_never_calls_model() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let directory = tempfile::tempdir().unwrap();
    let (upstream_address, requests) = start_upstream().await;
    let running = start(
        directory.path(),
        upstream_address,
        r#"{"permissionExplainerEnabled":false}"#,
    )
    .await;
    let (status, body) = request(running.address, EXPLAIN, Some(AUTH)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!({"success": false, "error": "permission.explain.disabled"})
    );
    assert!(requests.lock().unwrap().is_empty());
    stop(running).await;
}

/// SDV for the default of the feature switch on a started server.
/// # Brief
/// Without the switch, and with a switch nested under permissions instead of the documented top
/// level key, the feature stays on: an unknown request reports request_not_found and the model is
/// never called.
#[tokio::test]
async fn sdv_server_explain_enabled_by_default() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for settings in [
        "{}",
        r#"{"permissions":{"permissionExplainerEnabled":false}}"#,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (upstream_address, requests) = start_upstream().await;
        let running = start(directory.path(), upstream_address, settings).await;
        let (status, body) = request(running.address, EXPLAIN, Some(AUTH)).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            body,
            json!({"success": false, "error": "permission.explain.request_not_found"}),
            "settings: {settings}"
        );
        assert!(requests.lock().unwrap().is_empty(), "settings: {settings}");
        stop(running).await;
    }
}
