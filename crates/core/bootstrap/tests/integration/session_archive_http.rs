//! 通过真实回环 HTTP 核对会话标签、归档、状态栏与删除：`session.update` 的 `tag`、`title` 与
//! `time.archived` 经 session-controller 分发给标签、标题与归档插件，会话列表默认过滤归档会话，
//! `session.statusline` 只在 v2 提供，未配置命令时报告失败，配置了命令时返回命令的标准输出，
//! 删除端点由会话插件提供。服务重启后，上一个进程留下的会话（未在本进程打开）同样可以改名、
//! 打标签、归档与删除。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::{env, fs, io, net::SocketAddr, path::Path, process::Command, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-session-archive-test";
const DEADLINE: Duration = Duration::from_secs(10_u64);
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
/// 留到服务重启之后再操作的会话。
const KEPT: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f1";

/// `--exact` name of a test in this file, whether it builds alone or as a module of `integration`.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

/// SDV for session tag, archive, statusline and delete over loopback HTTP.
/// # Brief
/// A session is tagged through `session.update` while reserved tags are 400, archiving hides it from
/// the default list and stamps `time.archived`, `includeArchived=true` lists it, unarchiving brings it
/// back, the v2 statusline endpoint reports `succeeded: false` because no command is configured, a
/// configured `statusLine` command returns its stdout,
/// `DELETE` removes the session. After a restart, a session left by the previous process (never opened
/// in this one) is still listed, renamed, tagged, archived and deleted.
#[tokio::test]
async fn sdv_session_tag_archive_statusline_and_delete_over_loopback_http() {
    const ROOT: &str = "CODEAGENT_SESSION_ARCHIVE_TEST_DIR";
    let Some(root) = env::var_os(ROOT) else {
        // Only the temporary workspace may run the test's statusLine command.
        // Trust comes from the test user's .cac.json, independent of settings.json.
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let canonical = fs::canonicalize(&workspace).unwrap();
        let path = canonical.to_string_lossy();
        let key = path
            .strip_prefix(r"\\?\")
            .unwrap_or(&path)
            .replace('\\', "/");
        fs::write(
            home.path().join(".cac.json"),
            json!({"projects":{(key):{"hasTrustDialogAccepted":true}}}).to_string(),
        )
        .unwrap();
        let data = home.path().join("data");
        let status = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                exact_test_name("sdv_session_tag_archive_statusline_and_delete_over_loopback_http")
                    .as_str(),
                "--nocapture",
            ])
            .current_dir(&workspace)
            .env(ROOT, &data)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("CODEAGENT3_CONFIG_DIR", home.path().join(".cac"))
            .env("CODEAGENT3_SETTINGS_DIR", data.join("config"))
            .env_remove("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
            .status()
            .unwrap();
        assert!(status.success());
        assert!(data.join("config/settings.json").is_file());
        assert!(!home.path().join(".cac/settings.json").exists());
        return;
    };
    let directory = Path::new(&root);
    let (address, stop, server) = start(directory, None).await;
    // 服务开始监听后会话路由仍在装配；等列表接口可用后再发送业务请求。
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
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    let by_id = format!("/api/v1/session/{SESSION}");
    let update = format!("/api/v2/session/{SESSION}");
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": KEPT })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");

    // 标签：自定义标签写入后可以在会话响应里读到；保留字按无效请求拒绝。
    let (status, body) = request(address, "PATCH", &update, Some(json!({ "tag": "feat" }))).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["tag"], "feat", "{body}");
    let (status, body) = request(address, "GET", &by_id, None).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["tag"], "feat", "{body}");
    for reserved in ["archived", "all"] {
        let (status, body) =
            request(address, "PATCH", &update, Some(json!({ "tag": reserved }))).await;
        assert_eq!(status, 400_u16, "{reserved}: {body}");
    }

    // 归档：默认列表不再包含该会话，`includeArchived=true` 时可见，并带归档时间。
    let (status, body) = request(
        address,
        "PATCH",
        &update,
        Some(json!({ "time": { "archived": 1_i64 } })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    let (_, listed) = request(address, "GET", "/api/v1/session", None).await;
    assert!(
        !lists(&listed, SESSION),
        "archived session is hidden by default: {listed}"
    );
    let (status, listed) =
        request(address, "GET", "/api/v1/session?includeArchived=true", None).await;
    assert_eq!(status, 200_u16, "{listed}");
    assert!(lists(&listed, SESSION), "{listed}");
    let (status, body) = request(address, "GET", &by_id, None).await;
    assert_eq!(status, 200_u16, "{body}");
    assert!(
        body["time"]["archived"].is_number(),
        "archived session carries its archive time: {body}"
    );

    // 取消归档：会话回到默认列表，不再带归档时间。
    let (status, body) = request(address, "PATCH", &update, Some(json!({ "time": {} }))).await;
    assert_eq!(status, 200_u16, "{body}");
    let (_, listed) = request(address, "GET", "/api/v1/session", None).await;
    assert!(lists(&listed, SESSION), "{listed}");
    let (_, body) = request(address, "GET", &by_id, None).await;
    assert!(
        body["time"].get("archived").is_none(),
        "unarchived session has no archive time: {body}"
    );

    // 状态栏：没有配置命令，端点报告失败；v1 不提供这个端点。
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/statusline"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, json!({ "succeeded": false }), "{body}");
    let (status, _) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION}/statusline"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 404_u16, "statusline is v2-only");

    // 删除：端点由会话插件提供，删除后会话不再可读。
    let (status, body) = request(address, "DELETE", &by_id, None).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, json!(true), "{body}");
    let (status, _) = request(address, "GET", &by_id, None).await;
    assert_eq!(status, 404_u16, "deleted session should be gone");
    let (status, _) = request(address, "DELETE", &by_id, None).await;
    assert_eq!(status, 404_u16, "deleting twice should report not found");

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    // 服务重启：上一个进程留下的会话没有在本进程打开，改名、标签、归档与删除照常生效。
    let (address, stop, server) = start(directory, None).await;
    timeout(DEADLINE, async {
        loop {
            let (status, listed) = request(address, "GET", "/api/v1/session", None).await;
            if status == 200_u16 && lists(&listed, KEPT) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20_u64)).await;
        }
    })
    .await
    .unwrap();
    let kept_id = format!("/api/v1/session/{KEPT}");
    let kept_update = format!("/api/v2/session/{KEPT}");
    let (status, body) = request(
        address,
        "PATCH",
        &kept_update,
        Some(json!({ "title": "Kept", "tag": "later" })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["title"], "Kept", "{body}");
    assert_eq!(body["tag"], "later", "{body}");
    let (status, body) = request(address, "GET", &kept_id, None).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["title"], "Kept", "{body}");
    assert_eq!(body["tag"], "later", "{body}");
    let (status, body) = request(
        address,
        "PATCH",
        &kept_update,
        Some(json!({ "time": { "archived": 1_i64 } })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    let (_, listed) = request(address, "GET", "/api/v1/session", None).await;
    assert!(
        !lists(&listed, KEPT),
        "archived session is hidden by default: {listed}"
    );
    let (status, body) = request(address, "DELETE", &kept_id, None).await;
    assert_eq!(status, 200_u16, "{body}");
    let (status, _) = request(address, "GET", &kept_id, None).await;
    assert_eq!(status, 404_u16, "deleted session should be gone");

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    // 状态栏命令：用户设置里配置了 `statusLine` 时，端点执行命令并返回它的标准输出。
    let settings = r#"{"statusLine":{"type":"command","command":"echo ok"}}"#;
    let (address, stop, server) = start(directory, Some(settings)).await;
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
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION })),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/statusline"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(
        body,
        json!({ "output": "ok", "succeeded": true, "command": "echo ok" }),
        "{body}"
    );

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 会话列表（JSON 数组）是否包含这个会话。
fn lists(listed: &Value, session: &str) -> bool {
    listed
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["id"] == session))
}

/// 启动真实服务；对话运行时不发起模型请求，这里不需要模型目录。
///
/// 用户设置取自独占的配置目录，不读开发者的真实设置：`settings` 是用户设置文件的内容，
/// `None` 表示空设置。
async fn start(
    directory: &Path,
    settings: Option<&str>,
) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let config_dir = directory.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let settings = settings.unwrap_or("{}");
    std::fs::write(config_dir.join("settings.json"), settings).unwrap();
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server)
}

/// 发送一次带启动令牌的请求，返回状态码与 JSON 响应体。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers
            .split_whitespace()
            .nth(1_usize)
            .unwrap()
            .parse()
            .unwrap();
        // 错误响应可能没有 JSON 正文，这时保留原始文本便于断言信息。
        let body = serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}
