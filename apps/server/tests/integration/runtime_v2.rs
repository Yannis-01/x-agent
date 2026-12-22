//! 从宿主公开接口验证 session-controller 的会话控制路由经过真实宿主的 HTTP 访问。

use core_bootstrap::LocalService;
use std::{net::SocketAddr, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 向运行中的本机服务发送一次请求，返回完整的 HTTP/1.1 响应文本。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: &str,
) -> String {
    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    let authorization = bearer.map_or(String::new(), |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        connection.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    response
}

/// 拆出状态行和响应体；响应体按 JSON 解析，既可能是对象，也可能是单独的值。
fn status_and_body(response: &str) -> (&str, serde_json::Value) {
    let status = response.split("\r\n").next().unwrap_or_default();
    let body = response
        .split_once("\r\n\r\n")
        .map_or("", |(_, body)| body)
        .trim();
    (
        status,
        serde_json::from_str(body)
            .unwrap_or_else(|error| panic!("body is not JSON ({error}): {body}")),
    )
}

/// 两条会话控制路由由 session-controller 插件注册：真实宿主启动后可经 HTTP 访问，
/// 并且同样受宿主访问中间件的凭据检查约束。
#[tokio::test]
async fn session_controller_routes_are_served_by_the_running_host() {
    const TOKEN: &str = "session-controller-server-token";
    const SESSION: &str = "00000000-0000-4000-8000-000000000011";
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open_with_profile(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
        &Default::default(),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    // 服务开始监听后还要完成路由装配；健康检查通过后才发送业务请求。
    tokio::time::timeout(Duration::from_secs(5), async {
        while !request(address, "GET", "/health", None, "")
            .await
            .starts_with("HTTP/1.1 200")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host must become ready");

    // 插件路由在进入处理函数前先核对会话是否可见，所以先通过宿主创建会话。
    let new_session = serde_json::json!({ "sessionId": SESSION }).to_string();
    let created = request(
        address,
        "POST",
        "/api/v1/session",
        Some(TOKEN),
        &new_session,
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");

    let prompt_path = format!("/api/v2/session/{SESSION}/prompt_async");
    let body = r#"{"parts":[{"type":"text","text":"我叫小林"}]}"#;
    let refused = request(address, "POST", &prompt_path, None, body).await;
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");

    let accepted = request(address, "POST", &prompt_path, Some(TOKEN), body).await;
    let (status, receipt) = status_and_body(&accepted);
    assert!(status.starts_with("HTTP/1.1 202"), "{accepted}");
    assert_eq!(receipt["status"], "started", "{receipt}");

    let abort_path = format!("/api/v2/session/{SESSION}/abort");
    // 提交后模型立即答复，中止请求到达时通常已没有活动任务；未受理同样是成功响应。
    let aborted = request(address, "POST", &abort_path, Some(TOKEN), "").await;
    let (status, aborted) = status_and_body(&aborted);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(
        aborted,
        serde_json::json!({"id": SESSION, "status": "idle", "aborted": false}),
        "{aborted}"
    );

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}

/// 不指定 ID 创建会话时，系统分配 UUID v4；会话转录落在 `<data-dir>/.cac/projects/` 下，
/// 不再使用旧版的 `session-<毫秒>-<后缀>` ID 与 `session/projects` 目录。
#[tokio::test]
async fn a_generated_session_is_a_uuid_v4_stored_under_dot_cac_projects() {
    const TOKEN: &str = "session-storage-server-token";
    let data = tempfile::tempdir().unwrap();
    // 这里只验证会话 ID 与存储位置，不发起模型请求，按默认配置启动即可。
    let service = LocalService::open_with_profile(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        TOKEN,
        &Default::default(),
    )
    .await
    .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !request(address, "GET", "/health", None, "")
            .await
            .starts_with("HTTP/1.1 200")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host must become ready");

    let created = request(address, "POST", "/api/v1/session", Some(TOKEN), "{}").await;
    let (status, session) = status_and_body(&created);
    assert!(status.starts_with("HTTP/1.1 200"), "{created}");
    let id = session["id"].as_str().unwrap();

    // UUID v4：8-4-4-4-12 的小写十六进制，版本位为 4，变体位为 8/9/a/b。
    let groups: Vec<usize> = id.split('-').map(str::len).collect();
    assert_eq!(groups, [8, 4, 4, 4, 12], "{id}");
    assert!(
        id.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) || byte == b'-'),
        "{id}"
    );
    assert_eq!(&id[14..15], "4", "{id}");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");

    // 转录只出现在 `.cac/projects/<项目目录>/<会话 ID>.jsonl`。
    let projects = data.path().join(".cac").join("projects");
    let stored: Vec<_> = std::fs::read_dir(&projects)
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join(format!("{id}.jsonl")))
        .filter(|path| path.is_file())
        .collect();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(!data.path().join("session").join("projects").exists());

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}
