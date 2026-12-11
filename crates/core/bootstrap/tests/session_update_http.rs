//! 通过真实回环 HTTP 核对会话更新：v1 和 v2 的 `session.update` 都由 session-controller 分发给权限插件切换权限模式，
//! 并把实际生效的模式返回给调用方；会话详情带上权限插件保存的当前生效模式，创建会话的响应向权限插件查询后给出。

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

const AUTH: &str = "local-session-update-test";
const DEADLINE: Duration = Duration::from_secs(10);

/// SDV for `session.update` on v1 and v2.
/// # Brief
/// A session switches to `acceptEdits` and back to `default` through both API versions, each response
/// reports the effective mode, the session detail reports the mode saved by the permission plugin,
/// a session created with a mode once the permission plugin answers reports it in the create
/// response and in the detail before any permission decision, an unknown mode is 400, and a request
/// without a token is 401.
#[tokio::test]
async fn sdv_session_update_switches_the_permission_mode_on_v1_and_v2() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    // 服务开始监听后会话路由仍在装配；等列表接口可用后再发送业务请求。
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, None, "GET", "/api/v1/session", None).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let session = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    let created = json!({ "sessionId": session });
    let (status, body) = request(address, None, "POST", "/api/v1/session", Some(created)).await;
    assert_eq!(status, 200, "{body}");

    for (version, mode) in [
        ("v1", "acceptEdits"),
        ("v2", "default"),
        ("v2", "acceptEdits"),
        ("v1", "default"),
    ] {
        let path = format!("/api/{version}/session/{session}");
        let (status, body) = request(
            address,
            None,
            "PATCH",
            &path,
            Some(json!({ "permission_mode": mode })),
        )
        .await;
        assert_eq!(status, 200, "{version}: {body}");
        assert_eq!(body["id"], session, "{version}: {body}");
        assert_eq!(body["permission_mode"], mode, "{version}: {body}");
        let (status, detail) = request(address, None, "GET", &path, None).await;
        assert_eq!(status, 200, "the session survives the update");
        assert_eq!(
            detail["permission_mode"], mode,
            "{version}: the session detail reports the effective mode: {detail}"
        );
    }

    // 创建会话的响应向权限插件查询生效的模式；上面切换成功说明权限插件已经可以回答。
    let plain = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f1";
    let created = json!({ "sessionId": plain, "permission_mode": "plan" });
    let (status, body) = request(address, None, "POST", "/api/v2/session", Some(created)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["permission_mode"], "plan",
        "the create response reports the mode given at creation: {body}"
    );
    // 这个会话还没有做过任何权限判定；详情里的模式来自创建响应那次查询保存的结果。
    let (status, detail) = request(
        address,
        None,
        "GET",
        &format!("/api/v2/session/{plain}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(
        detail["permission_mode"], "plan",
        "the session detail reports the mode the permission plugin saved: {detail}"
    );

    let unknown = format!("/api/v2/session/{session}");
    let (status, body) = request(
        address,
        None,
        "PATCH",
        &unknown,
        Some(json!({ "permission_mode": "no-such-mode" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let missing = format!("/api/v2/session/00000000-0000-4000-8000-000000000000");
    let (status, body) = request(
        address,
        None,
        "PATCH",
        &missing,
        Some(json!({ "permission_mode": "default" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = request(
        address,
        Some(""),
        "PATCH",
        &unknown,
        Some(json!({ "permission_mode": "default" })),
    )
    .await;
    assert_eq!(status, 401);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 启动真实服务；对话运行时不发起模型请求，这里不需要模型目录。
async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server)
}

/// 发送一次请求；`token` 为 None 时带启动令牌，为空字符串时不带令牌。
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
        // 错误响应可能没有 JSON 正文，这时保留原始文本便于断言信息。
        let body = serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}
