//! 真实监听下的会话发现与所有者隔离。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::LocalService;
use serde_json::Value;
use std::net::SocketAddr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
};

#[tokio::test]
async fn lists_visible_sessions_with_a_strictly_advancing_cursor() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir(data.path().join("db")).unwrap();
    let store = SqliteStore::open(data.path().join("db/codeagent.sqlite")).unwrap();
    for (workspace, owner) in [("owner", "local-user"), ("foreign", "other-user")] {
        store
            .create_workspace(
                workspace,
                owner,
                "../../crates/core/runtime/bootstrap",
                "p",
                "now",
            )
            .unwrap();
    }
    for (workspace, session, deadline) in [
        ("owner", "a%/会话", "2031-02-03T01:04:05.006Z"),
        ("owner", "z", "now"),
        ("foreign", "b-foreign", "2032-03-04T05:06:07Z"),
    ] {
        store
            .create_session(session, workspace, "config", deadline, "now")
            .unwrap();
    }
    drop(store);
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), "catalog-key")
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, ended) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = ended.await;
    }));
    assert!(
        get(addr, "/api/v1/sessions", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let authorization = "Authorization: Bearer catalog-key\r\n";
    assert!(
        get(addr, "/api/v1/sessions?limit=0", authorization)
            .await
            .starts_with("HTTP/1.1 400")
    );
    let first = get(addr, "/api/v1/sessions?limit=1", authorization).await;
    let first = page(&first);
    assert_eq!(first["sessions"][0]["session_id"], "a%/会话");
    assert_eq!(
        first["sessions"][0]["retention_until"],
        "2031-02-03T01:04:05.006Z"
    );
    assert_eq!(first["next_after"], "a%/会话");
    let second = get(
        addr,
        "/api/v1/sessions?limit=1&after=a%25%2F%E4%BC%9A%E8%AF%9D",
        authorization,
    )
    .await;
    let second = page(&second);
    assert_eq!(second["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(second["sessions"][0]["session_id"], "z");
    assert!(second["sessions"][0].get("retention_until").is_none());
    assert!(second["next_after"].is_null());
    let _ = stop.send(());
    running.await.unwrap().unwrap();
}

fn page(response: &str) -> Value {
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

async fn get(address: SocketAddr, uri: &str, headers: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!("GET {uri} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{headers}\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}
