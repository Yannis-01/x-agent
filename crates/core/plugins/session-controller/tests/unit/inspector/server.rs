//! Page registry, document serving and API dispatch over a real loopback listener.

use super::{BoxFuture, InspectorHost, Page, PageHandler, PageRequest, PageResponse};
use std::{net::SocketAddr, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

struct Echo;

impl PageHandler for Echo {
    fn handle(&self, request: PageRequest) -> BoxFuture<'_, PageResponse> {
        Box::pin(async move {
            PageResponse::json(&serde_json::json!({
                "method": request.method,
                "path": request.path,
                "x": request.query_value("x"),
            }))
        })
    }
}

async fn get(base: &str, path: &str) -> (u16, String) {
    let addr: SocketAddr = base.trim_start_matches("http://").parse().unwrap();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked(body)
    } else {
        body.to_owned()
    };
    (status, body)
}

fn decode_chunked(body: &str) -> String {
    let mut rest = body;
    let mut out = String::new();
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        if tail.len() < size {
            break;
        }
        out.push_str(&tail[..size]);
        rest = tail[size..].strip_prefix("\r\n").unwrap_or_default();
    }
    out
}

#[tokio::test]
async fn serves_page_documents_and_dispatches_page_apis() {
    let host = InspectorHost::start(
        0,
        vec![Page::new(
            "network",
            "网络",
            "test page",
            "<html>network-page</html>",
            Arc::new(Echo),
        )],
    )
    .await
    .unwrap();
    let base = format!("http://127.0.0.1:{}", host.port);

    let (status, body) = get(&base, "/api/pages").await;
    assert_eq!(status, 200);
    assert!(body.contains("network"));
    assert!(body.contains("\"url\":\"/pages/network\""));

    let (status, body) = get(&base, "/pages/network").await;
    assert_eq!(status, 200);
    assert!(body.contains("network-page"));

    let (status, body) = get(&base, "/api/pages/network/echo?x=1").await;
    assert_eq!(status, 200);
    assert!(body.contains("\"path\":\"echo\""));
    assert!(body.contains("\"x\":\"1\""));

    host.stop().await;
    assert!(
        TcpStream::connect(base.trim_start_matches("http://"))
            .await
            .is_err()
    );
}
