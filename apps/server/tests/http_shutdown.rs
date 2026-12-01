//! 检查尚未读完的请求正文不会延误正常停机。

use core_bootstrap::{LocalService, ServiceState, StatusFile};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

const TOKEN: &str = "http-shutdown-fixture";

async fn pending_json(addr: SocketAddr, path: &str, headers: &str) -> TcpStream {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    // 100 Continue 表示服务已进入正文读取阶段，测试客户端随后等待停机。
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nExpect: 100-continue\r\nContent-Type: application/json\r\nContent-Length: 16\r\n{headers}\r\n"
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let expected = b"HTTP/1.1 100 Continue\r\n\r\n";
    let mut interim = [0; 25];
    timeout(Duration::from_secs(3), socket.read_exact(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&interim, expected);
    socket
}

#[tokio::test]
async fn admitted_requests_without_complete_json_do_not_delay_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let authorization = format!("Authorization: Bearer {TOKEN}\r\n");
    let pending_write = pending_json(addr, "/api/v1/sessions", &authorization).await;
    let origin = format!("Origin: http://{addr}\r\n");
    let pending_exchange = pending_json(addr, "/api/v1/auth/browser/redeem", &origin).await;

    stop.send(()).unwrap();
    timeout(Duration::from_secs(3), serve)
        .await
        .expect("incomplete JSON body prevented graceful shutdown")
        .unwrap()
        .unwrap();
    assert_eq!(
        StatusFile::new(directory.path())
            .read()
            .unwrap()
            .unwrap()
            .state,
        ServiceState::Stopped,
    );
    for mut socket in [pending_write, pending_exchange] {
        let mut payload = String::new();
        timeout(Duration::from_secs(1), socket.read_to_string(&mut payload))
            .await
            .unwrap()
            .unwrap();
        assert!(payload.starts_with("HTTP/1.1 503"), "{payload}");
    }
}
