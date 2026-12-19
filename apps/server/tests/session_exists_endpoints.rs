//! 会话存在性检查的 HTTP 黑盒：真实 `LocalService` + 真实 TCP socket。
//!
//! 覆盖本次「会话操作接入存在性检查」的端点级行为：
//!
//! - 不存在的会话：媒体、回顾、提示建议、worktree 退出、v1 压缩一律 404（此前分别是
//!   200 空 / 200 `no-turn` / 200 全 null / 410 / 200 `true`）；
//! - 存在的会话：同样这些端点给出各自的业务状态（媒体 200、worktree 410「没有工作树」），
//!   证明 404 是「会话不存在」专属，而不是把所有请求都打成 404。
//!
//! 服务从 `USERPROFILE` / `HOME` 推导用户级目录、从当前目录推导项目级配置，因此启动前把
//! 两者都指向测试自己的临时目录。环境变量与当前目录是进程级状态，本文件的用例用同一把锁
//! 串行执行。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::{future::pending, net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

/// 本机启动器的名字，同时作为 Bearer 令牌。
const LAUNCHER: &str = "session-exists-smoke";
/// 形状合法、但从未存在的会话 ID。
const MISSING: &str = "00000000-0000-4000-8000-000000000000";

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let body = body.map_or_else(String::new, |value| value.to_string());
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\
         Authorization: Bearer {LAUNCHER}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(
        Duration::from_secs(10),
        socket.read_to_string(&mut response),
    )
    .await
    .expect("server did not answer within 10s")
    .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON `{body}`: {error}"))
    };
    (status, json)
}

/// 环境变量与当前目录的隔离。
struct Fixture {
    _data: tempfile::TempDir,
    _home: tempfile::TempDir,
    previous_directory: PathBuf,
}

impl Fixture {
    async fn enter() -> Self {
        let home = tempfile::tempdir().unwrap();
        let previous_directory = std::env::current_dir().unwrap();
        // SAFETY: 调用方持有 `SERIAL`，本二进制内没有其他线程在此刻读写环境变量。
        unsafe {
            std::env::set_var("USERPROFILE", home.path());
            std::env::set_var("HOME", home.path());
        }
        Self {
            _data: tempfile::tempdir().unwrap(),
            _home: home,
            previous_directory,
        }
    }

    async fn start(&self) -> (SocketAddr, tokio::task::JoinHandle<std::io::Result<()>>) {
        let data = self._data.path().to_path_buf();
        let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), LAUNCHER)
            .await
            .unwrap();
        let address = service.local_addr().unwrap();
        let serve = tokio::spawn(service.serve_until(pending()));
        for _ in 0_i32..100_i32 {
            if TcpStream::connect(address).await.is_ok() {
                return (address, serve);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the service never accepted a connection");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: 同上，仍在 `SERIAL` 的保护之内。
        unsafe {
            let _ = std::env::set_current_dir(&self.previous_directory);
            std::env::remove_var("USERPROFILE");
            std::env::remove_var("HOME");
        }
    }
}

/// 不存在的会话：所有会话作用域的端点都给出「会话不存在」，不再回 200 空 / 200 `true` /
/// 410「没有工作树」。
#[tokio::test]
async fn an_absent_session_is_not_found_on_every_session_endpoint() {
    let _serial = SERIAL.lock().await;
    let fixture = Fixture::enter().await;
    let (address, serve) = fixture.start().await;

    // 媒体列表：此前直接透传媒体存储，孤儿会话目录会读成 200 空列表。
    let (status, body) = request(
        address,
        "GET",
        &format!("/api/v2/session/{MISSING}/media"),
        None,
    )
    .await;
    assert_eq!(status, 404, "media list must answer 404: {body}");
    assert_eq!(body["error"]["error_code"], "session.not_found", "{body}");

    // 回顾：此前无转录会回答 200 `result: "no-turn"`。
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/session/{MISSING}/recap"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 404, "recap must answer 404: {body}");

    // 提示建议：此前吞掉读取失败，回答 200 三字段全 null。
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/session/{MISSING}/suggestion"),
        None,
    )
    .await;
    assert_eq!(status, 404, "suggestion must answer 404: {body}");

    // worktree 退出：此前用「没有工作树」(410) 代替「会话不存在」。
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={MISSING}"),
        Some(&json!({ "action": "remove" })),
    )
    .await;
    assert_eq!(status, 404, "worktree exit must answer 404: {body}");

    // v1 压缩：此前连会话 ID 形状都不校验，当场回 200 `true` 再在后台失败。
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v1/session/{MISSING}/summarize"),
        Some(&json!({ "providerID": "p", "modelID": "m" })),
    )
    .await;
    assert_eq!(status, 404, "v1 summarize must answer 404: {body}");

    serve.abort();
}

/// 存在的会话：同一批端点给出各自的业务结果，证明 404 只属于「会话不存在」。
#[tokio::test]
async fn an_existing_session_keeps_its_business_status_codes() {
    let _serial = SERIAL.lock().await;
    let fixture = Fixture::enter().await;
    let (address, serve) = fixture.start().await;

    let (status, body) = request(address, "POST", "/api/v1/session", Some(&json!({}))).await;
    assert_eq!(status, 200, "session create must succeed: {body}");
    let session_id = body["id"].as_str().expect("created session has an id");

    // 媒体列表：会话存在，返回 200 空列表。
    let (status, body) = request(
        address,
        "GET",
        &format!("/api/v2/session/{session_id}/media"),
        None,
    )
    .await;
    assert_eq!(status, 200, "media list of an existing session: {body}");
    assert_eq!(body["items"], json!([]), "{body}");

    // worktree 退出：会话存在但没有工作树，仍是 410 而不是 404。
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={session_id}"),
        Some(&json!({ "action": "remove" })),
    )
    .await;
    assert_eq!(
        status, 410,
        "an existing session without a worktree stays 410: {body}"
    );

    serve.abort();
}
