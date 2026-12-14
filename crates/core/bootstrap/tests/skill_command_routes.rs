//! 技能、命令与斜杠命令接口迁到插件后，宿主访问中间件仍是唯一的鉴权边界。
//!
//! 这里通过真实监听端口和真实设备凭据验证：只读设备令牌可以读，但不能启用、
//! 禁用或删除技能；写令牌与启动器可以写；v1 与 v2 前缀都由插件登记的同一组
//! 处理器应答。

use core_bootstrap::{LocalService, device_credentials::TokenScope};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

const LAUNCHER: &str = "local-test-launcher";

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, serde_json::Value) {
    let authorization = token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let content_type = if body.is_empty() {
        String::new()
    } else {
        "Content-Type: application/json\r\n".to_owned()
    };
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("HTTP status");
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or_default();
    let json = if body.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(body).expect("response body is JSON")
    };
    (status, json)
}

async fn wait_until_serving(address: SocketAddr) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        if let Ok(mut stream) = TcpStream::connect(address).await
            && stream
                .write_all(
                    format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .is_ok()
        {
            let mut response = String::new();
            if stream.read_to_string(&mut response).await.is_ok()
                && response.starts_with("HTTP/1.1 200")
            {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not start serving within the deadline"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn plugin_owned_routes_keep_the_host_authorization_semantics() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), LAUNCHER)
        .await
        .unwrap();
    let devices = service.device_credentials().expect("device credentials");
    devices
        .register_device("reader", "local-user", "keychain:reader")
        .unwrap();
    devices
        .register_device("writer", "local-user", "keychain:writer")
        .unwrap();
    let read = devices
        .issue_token("reader", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let write = devices
        .issue_token("writer", &[TokenScope::Write], Duration::from_secs(60))
        .unwrap();
    let read = read.expose_secret();
    let write = write.expose_secret();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    wait_until_serving(address).await;

    // 读接口接受只读令牌；两个版本前缀都由插件登记的同名处理器应答。
    let read_paths = [
        "/api/v1/skill",
        "/api/v2/skill",
        "/api/v1/command",
        "/api/v2/command",
        "/api/v1/slash-command",
        "/api/v2/slash-command",
    ];
    for path in read_paths {
        let (status, body) = request(address, "GET", path, Some(read), "").await;
        assert_eq!(status, 200, "{path}: {body}");
    }

    // 只读设备令牌不能启用、禁用或删除技能：与迁移前一样在写作用域处被拒绝。
    let writes = [
        ("POST", "/api/v1/skill/disable"),
        ("POST", "/api/v2/skill/enable"),
        ("DELETE", "/api/v1/skill"),
        ("DELETE", "/api/v2/skill"),
        ("POST", "/api/v1/slash-command/execute"),
    ];
    for (method, path) in writes {
        let (status, body) = request(
            address,
            method,
            path,
            Some(read),
            r#"{"id":"missing","line":"/missing"}"#,
        )
        .await;
        assert_eq!(status, 401, "{method} {path}: {body}");
        assert_eq!(body["code"], "permission_denied", "{method} {path}");
    }

    // 写令牌通过写作用域检查；不存在的技能由处理器如实回答 404。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skill/disable",
        Some(write),
        r#"{"id":"missing"}"#,
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["code"], "not_found");

    // 启动器令牌仍然可以读。
    let (status, body) = request(address, "GET", "/api/v2/skill", Some(LAUNCHER), "").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.is_array());

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}
