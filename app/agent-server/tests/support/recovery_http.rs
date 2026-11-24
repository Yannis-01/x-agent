//! 备份、快照与恢复测试共享的本机 HTTP 请求。

use serde_json::Value;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

pub(super) const TOKEN: &str = "local-test-token";

pub(super) async fn request(addr: SocketAddr, method: &str, path: &str, body: &str) -> String {
    request_with_token(addr, method, path, Some(TOKEN), body).await
}

pub(super) async fn request_with_token(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> String {
    let authorization = token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    request_with_headers(addr, method, path, &authorization, body).await
}

pub(super) async fn request_with_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> String {
    request_with_deadline(addr, method, path, headers, body, Duration::from_secs(5)).await
}

pub(super) async fn request_with_deadline(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
    deadline: Duration,
) -> String {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket.write_all(format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{headers}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ).as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(deadline, socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

pub(super) fn json_body(response: &str) -> Value {
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
