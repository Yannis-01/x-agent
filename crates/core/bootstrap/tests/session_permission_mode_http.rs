//! `session.get` 的权限模式黑盒验证：创建时指定的模式、切换后的模式，以及重启内核之后的模式，
//! 都通过真实回环 HTTP 的 `GET /api/v1|v2/session/{id}` 查询，并且落在 `core-wire` 的顶层
//! `permission_mode` 字段上（`metadata.permission_mode` 同时保留）。
//!
//! 权限模式由权限插件写进会话元数据；会话的顶层字段是投影，不是另一份事实。因此这三个场景同时
//! 覆盖「权限插件写入元数据」「会话投影镜像顶层字段」和「转录重放后的查询」三段链路。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::{io, net::SocketAddr, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "session-permission-mode-http";
const DEADLINE: Duration = Duration::from_secs(10);
/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 启动 Core 并在后台开始服务，返回监听地址与停止句柄。
async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server)
}

/// 等会话路由装配完成：服务开始监听后路由仍在挂载，列表接口可用即视为就绪。
async fn wait_until_ready(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, "GET", "/api/v1/session", None, Some(AUTH)).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session routes did not become ready");
}

async fn stop_server(stop: oneshot::Sender<()>, server: JoinHandle<io::Result<()>>) {
    let _ = stop.send(());
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 发送一次请求；`body` 为 `Some` 时带 JSON 请求体。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let authorization = token.map_or_else(String::new, |token| format!("Authorization: Bearer {token}\r\n"));
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

/// 从 `GET /session/{id}` 读到的顶层权限模式（缺失时返回 `None`）。
fn top_level_mode(fetched: &Value) -> Option<&str> {
    fetched.get("permission_mode").and_then(Value::as_str)
}

/// 场景 1：创建会话时指定权限模式，`session.get` 能查到它，并且就在顶层 `permission_mode` 上。
#[tokio::test]
async fn a_session_created_with_a_permission_mode_reports_it_on_get() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    wait_until_ready(address).await;

    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID, "permission_mode": "plan" })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(
        top_level_mode(&created),
        Some("plan"),
        "创建响应应带出实际生效的模式：{created}"
    );

    let (status, fetched) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{fetched}");
    // 字段位置：顶层 `permission_mode` 是契约字段；`metadata` 里的同名键是事实来源，两者一致。
    assert_eq!(top_level_mode(&fetched), Some("plan"), "{fetched}");
    assert_eq!(
        fetched["metadata"]["permission_mode"],
        json!("plan"),
        "{fetched}"
    );

    stop_server(stop, server).await;
}

/// 场景 2：创建后切换权限模式，`session.get` 返回的是切换后的模式。
#[tokio::test]
async fn switching_the_permission_mode_after_creation_is_reported_on_get() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    wait_until_ready(address).await;

    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    let (status, switched) = request(
        address,
        "PATCH",
        &format!("/api/v2/session/{SESSION_ID}"),
        Some(json!({ "permission_mode": "acceptEdits" })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{switched}");
    assert_eq!(top_level_mode(&switched), Some("acceptEdits"), "{switched}");

    let (status, fetched) = request(
        address,
        "GET",
        &format!("/api/v2/session/{SESSION_ID}"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(top_level_mode(&fetched), Some("acceptEdits"), "{fetched}");
    assert_eq!(
        fetched["metadata"]["permission_mode"],
        json!("acceptEdits"),
        "{fetched}"
    );

    stop_server(stop, server).await;
}

/// 场景 3：重启内核后，权限模式从转录重放得到，`session.get` 查询依旧正确。
#[tokio::test]
async fn the_permission_mode_survives_a_restart() {
    let directory = tempfile::tempdir().unwrap();

    // 第一次运行：用非默认模式建立会话，然后正常停止服务。
    let (address, stop, server) = start(directory.path()).await;
    wait_until_ready(address).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID, "permission_mode": "plan" })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    stop_server(stop, server).await;

    // 重启后：会话只存在于磁盘，`session.get` 从元数据投影出同一个模式。
    let (address, stop, server) = start(directory.path()).await;
    wait_until_ready(address).await;
    let (status, fetched) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(top_level_mode(&fetched), Some("plan"), "{fetched}");
    assert_eq!(
        fetched["metadata"]["permission_mode"],
        json!("plan"),
        "{fetched}"
    );

    stop_server(stop, server).await;
}
