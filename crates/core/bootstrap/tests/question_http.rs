//! 通过真实回环 HTTP 核对问答接口：v1 与 v2 的同一条路由都可以访问。

use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use core_contracts::ModelRef;
use serde_json::{Value, json};
use std::{io, net::SocketAddr, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-question-http-test";
const DEADLINE: Duration = Duration::from_secs(10);

/// SDV for the question routes.
/// # Brief
/// The list, reply and reject routes answer under both v1 and v2; an unknown request
/// answers 404 and a request without a token answers 401.
#[tokio::test]
async fn sdv_question_routes_answer_under_both_versions() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    // 列表在两个版本下都可用：没有挂起项时返回空数组。
    for path in ["/api/v1/question", "/api/v2/question"] {
        let (status, body) = request(address, None, "GET", path, None).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert_eq!(body, json!([]), "{path}: {body}");
    }

    // 回复与拒绝在两个版本下都路由到处理器：不存在的请求答 404，而不是路由缺失。
    for version in ["v1", "v2"] {
        let reply = format!("/api/{version}/question/missing/reply");
        let (status, body) = request(
            address,
            None,
            "POST",
            &reply,
            Some(json!({"answers": [["ok"]]})),
        )
        .await;
        assert_eq!(status, 404, "{reply}: {body}");

        let reject = format!("/api/{version}/question/missing/reject");
        let (status, body) = request(address, None, "POST", &reject, None).await;
        assert_eq!(status, 404, "{reject}: {body}");
    }

    // 没有令牌的请求被拒绝。
    let (status, _) = request(address, Some(""), "GET", "/api/v2/question", None).await;
    assert_eq!(status, 401);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    // 这里不发起模型请求；目录只是服务启动需要的最小配置。
    let route = LoopbackModelProvider::new(
        "127.0.0.1:9".parse().unwrap(),
        "model-a",
        Some("key-a"),
    )
    .unwrap()
    .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: "first".into(),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    (address, stop, server)
}

/// 发送一次请求；	oken 为 None 时带启动令牌，为空字符串时不带令牌。
async fn request(
    address: SocketAddr,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let authorization = match token {
            None => format!("Authorization: Bearer {AUTH}\r\n"),
            Some(_) => String::new(),
        };
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}
