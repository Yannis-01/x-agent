//! `session.cd` 信任声明语义真实 HTTP 黑盒。
//!
//! 使用真实 `LocalService`、真实回环 HTTP、真实配置目录隔离（子进程设置 HOME /
//! CODEAGENT3_CONFIG_DIR），覆盖：
//! - `trust=true` 到未受信任目录：200、响应 `trusted=true`，信任状态经
//!   `GET /workspaces/trust` 可读到已登记；
//! - 显式 `trust=false` 到未受信任目录：403 `workspace.not_trusted`，会话目录保持原值；
//! - 省略 `trust` 到未受信任目录：200、响应 `trusted=false`，且不登记信任。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::{env, fs, net::SocketAddr, path::Path, process::Command, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-session-cd-trust-blackbox";
const SESSION: &str = "5a1b2c3d-4e5f-4678-89ab-cdef01234567";
const DEADLINE: Duration = Duration::from_secs(20_u64);
const ROOT_ENV: &str = "CODEAGENT_SESSION_CD_TRUST_TEST_DIR";

/// `--exact` name of this test, whether it builds alone or as a module of `integration`.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8(response).unwrap();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn wait_ready(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, "GET", "/api/v1/session", None).await;
            if status == 200_u16 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20_u64)).await;
        }
    })
    .await
    .unwrap();
}

async fn query_trust(address: SocketAddr, directory: &str) -> (u16, Value) {
    request(
        address,
        "GET",
        &format!(
            "/api/v2/workspaces/trust?directory={}",
            percent_encode(directory)
        ),
        None,
    )
    .await
}

async fn stop(stop: oneshot::Sender<()>, server: JoinHandle<std::io::Result<()>>) {
    let _ = stop.send(());
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 真实 HTTP 黑盒：`session.cd` 的 `trust=true` 登记并返回 `trusted=true`；显式 `trust=false`
/// 拒绝 403 `workspace.not_trusted`；缺省 `trust` 不拦截且不写信任。
#[tokio::test]
async fn session_cd_trust_semantics_over_loopback_http() {
    let Some(root) = env::var_os(ROOT_ENV) else {
        // 隔离 HOME 与配置目录，避免落盘到测试用户的真实 ~/.cac.json。
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("data");
        let status = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                exact_test_name("session_cd_trust_semantics_over_loopback_http").as_str(),
                "--nocapture",
            ])
            .env(ROOT_ENV, &data)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("CODEAGENT3_CONFIG_DIR", home.path().join(".cac"))
            .env("CODEAGENT3_SETTINGS_DIR", data.join("config"))
            .env_remove("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
            .status()
            .unwrap();
        assert!(status.success(), "child blackbox process failed");
        return;
    };

    let data = Path::new(&root);
    let work = data.join("work");
    let granted = data.join("granted");
    let denied = data.join("denied");
    let omitted = data.join("omitted");
    for directory in [&work, &granted, &denied, &omitted] {
        fs::create_dir_all(directory).unwrap();
    }
    // 每个目标目录各自作为 Git 仓库根，避免临时目录落在其他仓库内时继承其父目录的信任范围。
    for directory in [&granted, &denied, &omitted] {
        fs::create_dir_all(directory.join(".git")).unwrap();
    }
    let work_text = work.to_string_lossy().into_owned();
    let granted_text = granted.to_string_lossy().into_owned();
    let denied_text = denied.to_string_lossy().into_owned();
    let omitted_text = omitted.to_string_lossy().into_owned();

    let service = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop_sender, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    wait_ready(address).await;

    let (status, created) = request(
        address,
        "POST",
        &format!("/api/v1/session?directory={}", percent_encode(&work_text)),
        Some(json!({ "sessionId": SESSION })),
    )
    .await;
    assert_eq!(status, 200_u16, "create session: {created}");

    // 1. trust=true：登记信任并如实返回 trusted=true。
    let (status, changed) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/cd"),
        Some(json!({ "directory": granted_text, "trust": true })),
    )
    .await;
    assert_eq!(status, 200_u16, "cd trust=true: {changed}");
    assert_eq!(changed["directory"], json!(granted_text), "{changed}");
    assert_eq!(changed["trusted"], json!(true), "{changed}");
    let (status, trust) = query_trust(address, &granted_text).await;
    assert_eq!(status, 200_u16, "trust query after trust=true: {trust}");
    assert_eq!(trust["trusted"], json!(true), "{trust}");

    // 2. 显式 trust=false 且未受信任：403 workspace.not_trusted，目录不变、不登记信任。
    let (status, rejected) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/cd"),
        Some(json!({ "directory": denied_text, "trust": false })),
    )
    .await;
    assert_eq!(status, 403_u16, "cd trust=false: {rejected}");
    assert_eq!(
        rejected["error"]["error_code"],
        json!("workspace.not_trusted"),
        "{rejected}"
    );
    let (status, detail) =
        request(address, "GET", &format!("/api/v2/session/{SESSION}"), None).await;
    assert_eq!(status, 200_u16, "session detail: {detail}");
    assert_eq!(detail["directory"], json!(granted_text), "{detail}");
    let (status, trust) = query_trust(address, &denied_text).await;
    assert_eq!(status, 200_u16, "trust query after rejection: {trust}");
    assert_eq!(trust["trusted"], json!(false), "{trust}");

    // 3. 缺省 trust：不拦截、不写信任，响应如实为 trusted=false。
    let (status, changed) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/cd"),
        Some(json!({ "directory": omitted_text })),
    )
    .await;
    assert_eq!(status, 200_u16, "cd without trust: {changed}");
    assert_eq!(changed["directory"], json!(omitted_text), "{changed}");
    assert_eq!(changed["trusted"], json!(false), "{changed}");
    let (status, trust) = query_trust(address, &omitted_text).await;
    assert_eq!(status, 200_u16, "trust query after omitted trust: {trust}");
    assert_eq!(trust["trusted"], json!(false), "{trust}");

    stop(stop_sender, server).await;
}
