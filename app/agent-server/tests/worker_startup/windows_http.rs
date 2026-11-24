//! Worker 集成测试的真实回环 HTTP 客户端。

use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

pub(super) async fn http(address: SocketAddr, method: &str, path: &str, body: &str) -> String {
    http_with_bearer(address, method, path, body, "fixture-token").await
}

pub(super) async fn http_with_bearer(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    token: &str,
) -> String {
    http_with_headers(address, method, path, body, token, "").await
}

pub(super) async fn http_with_headers(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    token: &str,
    headers: &str,
) -> String {
    timeout(Duration::from_secs(20), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ).as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    })
    .await
    .expect("本机 Worker 集成 HTTP 请求超时")
}
