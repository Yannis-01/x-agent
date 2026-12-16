//! 未装配插件管理运行时的监听入口仍严格校验凭据、来源和命令。

use core_bootstrap::{LocalService, device_credentials::TokenScope};
use serde_json::{Value, json};
use std::{future::pending, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "plugin-admin-test-launcher";
const RUNTIME: &str = "GET /api/v1/plugins/worker.sample/runtime";
const UPGRADE: &str = "POST /api/v1/plugins/worker.sample/upgrade";

async fn request(
    address: SocketAddr,
    route: &str,
    token: Option<&str>,
    origin: bool,
    body: Option<Value>,
) -> u16 {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let auth = token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let origin = if origin {
        format!("Origin: http://{address}\r\n")
    } else {
        String::new()
    };
    let body = body.map_or_else(String::new, |body| body.to_string());
    let request = format!(
        "{route} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{auth}{origin}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn only_permitted_loopback_credentials_can_reach_the_plugin_runtime() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("test-device", "local-user", "test-secret")
        .unwrap();
    let device = credentials
        .issue_token(
            "test-device",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(30),
        )
        .unwrap();
    let operator = credentials
        .issue_token(
            "test-device",
            &[TokenScope::PluginManage],
            Duration::from_secs(30),
        )
        .unwrap();
    let address = service.local_addr().unwrap();
    let task = tokio::spawn(service.serve_until(pending()));
    assert_eq!(request(address, RUNTIME, None, false, None).await, 401);
    assert_eq!(
        request(address, RUNTIME, Some(device.expose_secret()), false, None).await,
        503
    );
    assert_eq!(
        request(
            address,
            RUNTIME,
            Some(operator.expose_secret()),
            false,
            None
        )
        .await,
        503
    );
    assert_eq!(
        request(address, RUNTIME, Some(operator.expose_secret()), true, None).await,
        401
    );
    assert_eq!(
        request(address, RUNTIME, Some(LAUNCHER), true, None).await,
        403
    );
    assert_eq!(
        request(address, RUNTIME, Some(LAUNCHER), false, None).await,
        503
    );

    let mut command = json!({"request_id":"rr","idempotency_key":"kk","expected_revision":1,
        "target_version":"1.2.3","package_sha256":"ab".repeat(32)});
    assert_eq!(
        request(
            address,
            UPGRADE,
            Some(device.expose_secret()),
            true,
            Some(command.clone())
        )
        .await,
        403
    );
    assert_eq!(
        request(
            address,
            UPGRADE,
            Some(device.expose_secret()),
            false,
            Some(command.clone())
        )
        .await,
        503
    );
    assert_eq!(
        request(
            address,
            UPGRADE,
            Some(LAUNCHER),
            false,
            Some(command.clone())
        )
        .await,
        503
    );
    command["package_sha256"] = json!("not-a-digest");
    assert_eq!(
        request(address, UPGRADE, Some(LAUNCHER), false, Some(command)).await,
        400
    );
    task.abort();
}
