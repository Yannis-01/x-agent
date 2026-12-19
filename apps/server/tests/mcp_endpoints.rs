//! 通过真实 TCP socket 测试 MCP 端点。
//!
//! 与 `skill_command_endpoints.rs` 相同，本套件以客户端的方式驱动真实的
//! `LocalService`，证明 `core-openapi` 契约里的 7 个 MCP 操作已接入生产组合根，
//! 并按 v1、v2 的差别返回结果。它还会让服务连接一台真实的 stdio 服务器
//! （本测试程序的一个副本），确认服务器的工具进入了模型的工具清单。
//!
//! 服务从 `USERPROFILE` / `HOME` 推导用户级目录，从当前目录推导项目级配置，
//! 所以启动前把三者都指向测试自己的临时目录。环境变量和当前目录是进程级状态，
//! 本文件里的测试用同一把锁串行执行。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::io::BufRead;
use std::{future::pending, net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "mcp-smoke-fixture";
/// 带上这个环境变量时，本测试程序充当一台最小的 MCP 服务器。
const SERVER_ENV: &str = "CODEAGENT_MCP_TEST_SERVER";
/// 充当服务器的测试在本程序里的名字。
const SERVER_TEST: &str = "stdio_server_helper";
/// 带上这个环境变量时，服务器在列出工具之后向客户端发起一条问询。
const QUESTION_ENV: &str = "CODEAGENT_MCP_TEST_QUESTION";
/// 服务器发起问询时使用的请求编号。
const QUESTION_ID: &str = "question-1";

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let body = body.map_or_else(String::new, |value| value.to_string());
    let mut socket = TcpStream::connect(address).await.unwrap();
    let authorization = token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{authorization}\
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

/// 环境变量与当前目录的隔离。Rust 按字段声明顺序 drop，所以恢复环境的
/// 字段放在持有锁的字段之前。
struct Fixture {
    _data: tempfile::TempDir,
    _home: tempfile::TempDir,
    project: PathBuf,
    previous_directory: PathBuf,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    async fn enter() -> Self {
        let serial = SERIAL.lock().await;
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let previous_directory = std::env::current_dir().unwrap();
        // SAFETY: 调用方持有 `SERIAL`，本二进制内没有其他线程在此刻读写环境变量。
        unsafe {
            std::env::set_var("USERPROFILE", home.path());
            std::env::set_var("HOME", home.path());
            std::env::set_current_dir(project.path()).unwrap();
        }
        Self {
            _data: tempfile::tempdir().unwrap(),
            _home: home,
            project: project.path().to_path_buf(),
            previous_directory,
            _serial: serial,
        }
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

async fn start(fixture: &Fixture) -> (SocketAddr, tokio::task::JoinHandle<std::io::Result<()>>) {
    let data = fixture._data.path().to_path_buf();
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(service.serve_until(pending()));
    for _ in 0_i32..50_i32 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (address, serve)
}

/// 等到 `name` 的状态满足条件。
async fn wait_for(address: SocketAddr, name: &str, done: impl Fn(&str) -> bool) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (status, body) = request(address, "GET", "/api/v2/mcp", Some(LAUNCHER), None).await;
        assert_eq!(status, 200, "{body}");
        let entry = body.get(name).expect("the server is listed");
        if done(entry["status"].as_str().unwrap_or_default()) {
            return entry.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{name} did not settle: {entry}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 一台列出工具后会向用户发起问询的 stdio 服务器。
fn questioning_server(name: &str) -> Value {
    let mut server = stdio_server(name);
    server["config"]["env"][QUESTION_ENV] = json!("1");
    server
}

/// 打开一个工作区的事件流，返回响应状态行之后的部分。
///
/// # Panics
///
/// 事件流没有在限定时间内返回 200 时 panic。
async fn open_event_stream(
    address: SocketAddr,
    directory: &str,
) -> tokio::io::BufReader<TcpStream> {
    let mut stream = tokio::io::BufReader::new(TcpStream::connect(address).await.unwrap());
    let path = format!("/api/v1/event?directory={directory}");
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {LAUNCHER}\r\n\
         Accept: text/event-stream\r\n\r\n"
    );
    stream.get_mut().write_all(head.as_bytes()).await.unwrap();
    let mut line = String::new();
    timeout(Duration::from_secs(10), stream.read_line(&mut line))
        .await
        .expect("the event stream did not answer within 10s")
        .unwrap();
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    stream
}

/// 从事件流里读到下一条指定类型的事件，返回它的属性。
async fn next_event(stream: &mut tokio::io::BufReader<TcpStream>, wanted: &str) -> Value {
    timeout(Duration::from_secs(20), async {
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0, "{wanted}");
            let Some(data) = line.trim_end().strip_prefix("data: ") else {
                continue;
            };
            let event: Value = serde_json::from_str(data)
                .unwrap_or_else(|error| panic!("invalid event `{data}`: {error}"));
            if event["type"] == wanted {
                return event["properties"].clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {wanted} event within 20s"))
}

fn stdio_server(name: &str) -> Value {
    let executable = std::env::current_exe().unwrap();
    json!({
        "source": "config",
        "name": name,
        "config": {
            "type": "stdio",
            "command": executable.to_string_lossy(),
            "args": ["--exact", SERVER_TEST, "--nocapture"],
            "env": { SERVER_ENV: "1" }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_operations_follow_the_contract_over_tcp() {
    let fixture = Fixture::enter().await;
    let (address, serve) = start(&fixture).await;

    // 每个端点都要求 token。
    for (method, path) in [
        ("GET", "/api/v1/mcp"),
        ("GET", "/api/v2/mcp"),
        ("POST", "/api/v1/mcp"),
        ("POST", "/api/v2/mcp"),
        ("DELETE", "/api/v1/mcp/x"),
        ("DELETE", "/api/v2/mcp/x"),
        ("POST", "/api/v1/mcp/x/connect"),
        ("POST", "/api/v2/mcp/x/connect"),
        ("POST", "/api/v1/mcp/x/disconnect"),
        ("POST", "/api/v2/mcp/x/disconnect"),
        ("POST", "/api/v2/mcp/kill"),
        ("POST", "/api/v2/mcp/x/elicitation/reply"),
    ] {
        let (status, _) = request(address, method, path, None, Some(&json!({}))).await;
        assert_eq!(status, 401, "{method} {path} without a token");
        let (status, _) = request(address, method, path, Some("wrong"), Some(&json!({}))).await;
        assert_eq!(status, 401, "{method} {path} with a wrong token");
    }

    // 还没有配置任何服务器。
    let (status, body) = request(address, "GET", "/api/v1/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({}));
    let (status, body) = request(address, "GET", "/api/v2/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({}));

    // TUI 调用时会自动带上它自己的目录，与服务的工作目录不同；接口照常回答，
    // 因为配置按服务的工作目录读取。`workspace` 无法解析成目录，仍然返回 400。
    let (status, body) = request(
        address,
        "GET",
        "/api/v2/mcp?directory=C:\\the-client-directory",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({}));
    let (status, body) = request(
        address,
        "GET",
        "/api/v1/mcp?workspace=w",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 400, "{body}");

    // 添加一台 stdio 服务器：v2 的路径与 v1 相同，请求体按契约解析。
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&stdio_server("smoke")),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["name"], "smoke");
    assert_eq!(body["mcpId"], "smoke");
    assert_eq!(body["isExist"], false);
    assert!(
        body["writeLocation"]
            .as_str()
            .unwrap()
            .ends_with(".mcp.json")
    );
    // 环境变量的值可能带有凭据，响应里不返回原值。
    assert_eq!(body["config"]["env"][SERVER_ENV], "***");

    // 配置写进了项目文件，文件里保留完整的值。
    let project_file = fixture.project.join(".mcp.json");
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&project_file).unwrap()).unwrap();
    assert_eq!(written["mcpServers"]["smoke"]["env"][SERVER_ENV], "1");

    let entry = wait_for(address, "smoke", |state| state == "connected").await;
    assert_eq!(entry["scope"], "project");
    // TUI 的 `/mcp` 命令带着它自己的目录请求状态，同样能列出已连接的服务器。
    let (status, body) = request(
        address,
        "GET",
        "/api/v2/mcp?directory=C:\\the-client-directory",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["smoke"]["status"], "connected", "{body}");
    assert_eq!(entry["transport"], "stdio");
    assert_eq!(entry["tool_count"].as_f64(), Some(3.0_f64));
    let tools: Vec<&str> = entry["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["broken_schema", "echo", "fail"]);
    assert_eq!(entry["tools"][1]["server"], "smoke");
    assert!(entry["tools"][1]["inputSchema"].is_object());
    assert!(entry.get("configPath").is_some(), "{entry}");

    // 再次添加同名服务器而不允许覆盖：409，已有配置不变。
    let mut no_overwrite = stdio_server("smoke");
    no_overwrite["isOverWrite"] = json!(false);
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/mcp",
        Some(LAUNCHER),
        Some(&no_overwrite),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/mcp",
        Some(LAUNCHER),
        Some(&stdio_server("smoke")),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["isExist"], true);

    // 市场安装没有提供；请求体不符合契约时返回 400。
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&json!({ "source": "market", "mcpId": "example" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&json!({ "source": "config" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&json!({ "source": "config", "name": "bad name", "config": { "type": "stdio", "command": "x" } })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, _) = request(address, "POST", "/api/v2/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 400);

    // 连接与断开：v1 返回布尔值，v2 返回完整状态。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/mcp/smoke/connect",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, true, "{body}");
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp/smoke/connect",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["name"], "smoke");
    assert_eq!(body["status"], "connected");
    assert_eq!(body["success"], true);
    assert_eq!(body["tool_count"].as_f64(), Some(3.0_f64));

    let (status, body) = request(
        address,
        "POST",
        "/api/v1/mcp/smoke/disconnect",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, true, "{body}");
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp/smoke/disconnect",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "disabled");
    assert_eq!(body["success"], true);

    // 没有配置的服务器：404。
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp/nowhere/connect",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");

    // 释放全部连接：没有连接时数量为零，不改动配置。
    let (status, body) = request(address, "POST", "/api/v2/mcp/kill", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["killed"].as_f64(), Some(0.0_f64));
    assert_eq!(body.as_object().unwrap().len(), 2);
    assert!(project_file.exists());

    // 答复一条不存在的问询：请求成立，但成功标志为假。
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp/smoke/elicitation/reply",
        Some(LAUNCHER),
        Some(&json!({ "action": "accept", "content": { "answer": "yes" } })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], false);
    assert!(body["message"].as_str().is_some());

    // 移除：指定的作用域里没有这台服务器时返回 404，默认移除生效的那个。
    let (status, body) = request(
        address,
        "DELETE",
        "/api/v1/mcp/smoke?scope=user",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let (status, body) =
        request(address, "DELETE", "/api/v2/mcp/smoke", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({ "deleted": true }));
    assert!(
        std::fs::read_to_string(&project_file)
            .unwrap()
            .find("\"smoke\"")
            .is_none()
    );
    let (status, body) =
        request(address, "DELETE", "/api/v1/mcp/smoke", Some(LAUNCHER), None).await;
    assert_eq!(status, 404, "{body}");

    serve.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_cannot_start_is_added_but_reported_as_failed() {
    let fixture = Fixture::enter().await;
    let (address, serve) = start(&fixture).await;

    let mut missing = json!({
        "source": "config",
        "name": "missing",
        "config": { "type": "stdio", "command": "a-program-that-does-not-exist-anywhere" }
    });
    missing["scope"] = json!("user");
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&missing),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true);
    // 用户级配置写在主目录的全局状态文件里，与重构前的产品一致。
    let location = body["writeLocation"].as_str().unwrap().replace('\\', "/");
    assert!(location.ends_with("/.cac.json"), "{location}");

    let (status, body) = request(address, "GET", "/api/v1/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["missing"]["status"], "failed");
    assert_eq!(body["missing"]["scope"], "user");
    assert!(body["missing"]["error"].as_str().is_some());

    // v1 的连接结果降级成布尔值：失败是 false。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/mcp/missing/connect",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, false, "{body}");

    let (status, body) = request(
        address,
        "DELETE",
        "/api/v2/mcp/missing",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");

    serve.abort();
}

/// 把一个目录放到 `PATH` 的最前面，守卫释放时恢复原来的 `PATH`。只有下面那个
/// Windows 专用的测试使用它，所以同样只在 Windows 上编译。
#[cfg(windows)]
struct PathPrefix {
    previous: Option<std::ffi::OsString>,
}

#[cfg(windows)]
impl PathPrefix {
    fn enter(directory: &std::path::Path) -> Self {
        let previous = std::env::var_os("PATH");
        // SAFETY: 本测试程序里的测试共用一把锁；改环境变量时没有其他测试在运行，
        // 服务尚未启动。
        unsafe {
            let mut paths = vec![directory.to_path_buf()];
            paths.extend(std::env::split_paths(
                previous.as_deref().unwrap_or_default(),
            ));
            std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        }
        Self { previous }
    }
}

#[cfg(windows)]
impl Drop for PathPrefix {
    fn drop(&mut self) {
        // SAFETY: 同上，此时服务已经停止。
        unsafe {
            match &self.previous {
                Some(previous) => std::env::set_var("PATH", previous),
                None => std::env::remove_var("PATH"),
            }
        }
    }
}

/// Windows 上，`npx` 这类命令的安装目录里同时有一个给类 Unix 系统用的同名脚本和
/// 一个 `.cmd`。启动器必须按系统查找可执行文件的顺序补全扩展名、选中 `.cmd`；
/// 先解析原名会选中那个脚本，而 Windows 无法启动它。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_without_an_extension_is_started_through_its_cmd_shim() {
    let fixture = Fixture::enter().await;
    let shims = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    std::fs::write(
        shims.path().join("mcp-shim.cmd"),
        format!(
            "@echo off\r\n\"{}\" --exact {SERVER_TEST} --nocapture\r\n",
            executable.display()
        ),
    )
    .unwrap();
    // 与 `.cmd` 同名、不带扩展名的脚本。它排在解析顺序的最前面，但不能被启动。
    std::fs::write(shims.path().join("mcp-shim"), "#!/bin/sh\nexit 0\n").unwrap();
    let _path = PathPrefix::enter(shims.path());
    let (address, serve) = start(&fixture).await;

    let config = json!({
        "source": "config",
        "name": "shim",
        "config": { "type": "stdio", "command": "mcp-shim", "env": { SERVER_ENV: "1" } }
    });
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&config),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true, "{body}");

    let entry = wait_for(address, "shim", |state| {
        state == "connected" || state == "failed"
    })
    .await;
    assert_eq!(
        entry["status"], "connected",
        "the shim must be started through its .cmd file: {entry}"
    );
    let tools: Vec<&str> = entry["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["broken_schema", "echo", "fail"]);

    let (status, body) = request(address, "DELETE", "/api/v2/mcp/shim", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    serve.abort();
}

/// 用户级的服务器写在主目录的全局状态文件 `.cac.json` 里，与重构前的产品一致；
/// 文件里其他功能的字段保持不变。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_scope_server_is_written_to_the_global_state_file() {
    let fixture = Fixture::enter().await;
    let state_file = fixture._home.path().join(".cac.json");
    std::fs::write(&state_file, r#"{"numStartups": 3}"#).unwrap();
    let (address, serve) = start(&fixture).await;

    let config = json!({
        "source": "config",
        "name": "user-smoke",
        "scope": "user",
        "config": { "type": "stdio", "command": "missing-mcp-program" }
    });
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&config),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true, "{body}");
    let location = body["writeLocation"].as_str().unwrap().replace('\\', "/");
    assert!(location.ends_with("/.cac.json"), "{location}");

    let entry = wait_for(address, "user-smoke", |state| state == "failed").await;
    assert_eq!(entry["scope"], "user");
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(value["numStartups"], 3_i64);
    assert_eq!(
        value["mcpServers"]["user-smoke"]["command"],
        "missing-mcp-program"
    );

    let (status, body) = request(
        address,
        "DELETE",
        "/api/v2/mcp/user-smoke",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(value["numStartups"], 3_i64);
    assert_eq!(value["mcpServers"], json!({}));
    serve.abort();
}

/// 服务器向用户发起问询时，客户端从事件流得知这条问询和它的结果，并通过答复接口
/// 回复；不符合服务器声明格式的答复被拒绝，问询继续等待。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_reaches_the_client_as_events_and_is_answered_over_http() {
    let fixture = Fixture::enter().await;
    let (address, serve) = start(&fixture).await;

    // 问询事件按会话路由，会话按工作区归并：先建一个会话，再订阅服务所在工作区的
    // 事件流，然后让服务器发起问询。
    let (status, session) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    assert!(
        session["id"].as_str().is_some_and(|id| !id.is_empty()),
        "{session}"
    );
    let directory: String = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                format!("%{:02X}", u32::from(c))
            }
        })
        .collect();
    let mut events = open_event_stream(address, &directory).await;

    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&questioning_server("asker")),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_for(address, "asker", |state| state == "connected").await;

    // 请求事件：客户端据此显示问询，并带上标识答复。
    let asked = next_event(&mut events, "mcp.elicitation_request").await;
    assert_eq!(asked["serverName"], "asker");
    assert_eq!(asked["mode"], "form");
    assert_eq!(asked["message"], "Which city?");
    assert_eq!(asked["requestedSchema"]["required"], json!(["city"]));
    let id = asked["elicitationId"].as_str().expect("a question id");
    assert!(!id.is_empty());

    // 不符合服务器声明格式的答复：400。
    let reply = "/api/v2/mcp/asker/elicitation/reply";
    let (status, body) = request(
        address,
        "POST",
        reply,
        Some(LAUNCHER),
        Some(&json!({ "elicitationId": id, "action": "accept", "content": { "city": 7_i64 } })),
    )
    .await;
    assert_eq!(status, 400, "{body}");

    // 合规的答复被接受，随后收到完成事件。
    let (status, body) = request(
        address,
        "POST",
        reply,
        Some(LAUNCHER),
        Some(&json!({
            "elicitationId": id,
            "action": "accept",
            "content": { "city": "Shanghai" }
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true, "{body}");
    let completed = next_event(&mut events, "mcp.elicitation_complete").await;
    assert_eq!(completed["serverName"], "asker");
    assert_eq!(completed["elicitationId"], id);

    serve.abort();
}

/// 当前目录，写成查询串里 `directory` 参数的值。
fn directory_query() -> String {
    std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                format!("%{:02X}", u32::from(c))
            }
        })
        .collect()
}

/// 断开之后的一段安静期里，事件流不再出现指定类型的事件。
async fn assert_no_event(stream: &mut tokio::io::BufReader<TcpStream>, wanted: &str) {
    let arrived = timeout(Duration::from_millis(1500), async {
        let mut line = String::new();
        loop {
            line.clear();
            if stream.read_line(&mut line).await.unwrap() == 0 {
                return false;
            }
            let Some(data) = line.trim_end().strip_prefix("data: ") else {
                continue;
            };
            let event: Value = serde_json::from_str(data).unwrap_or(Value::Null);
            if event["type"] == wanted {
                return true;
            }
        }
    })
    .await;
    assert!(
        !matches!(arrived, Ok(true)),
        "no further {wanted} event is expected"
    );
}

/// 工具列表变化的事件到达只订阅了工作区、没有创建会话的客户端。
///
/// 步骤与回放用例一致：添加、连接、断开。添加时服务器自动连接，工具变得可用，发布
/// 一次；显式连接重新握手，工具重新登记，再发布一次；断开后工具被移除，又发布一次。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_tool_list_reaches_a_workspace_client_without_a_session() {
    let fixture = Fixture::enter().await;
    let (address, serve) = start(&fixture).await;
    let directory = directory_query();
    // 只订阅服务所在工作区的事件流，不创建会话。
    let mut events = open_event_stream(address, &directory).await;
    async fn changed(stream: &mut tokio::io::BufReader<TcpStream>) {
        let event = next_event(stream, "mcp.tools.changed").await;
        assert_eq!(event, json!({ "server": "changer" }), "{event}");
    }

    let (status, body) = request(
        address,
        "POST",
        "/api/v2/mcp",
        Some(LAUNCHER),
        Some(&stdio_server("changer")),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_for(address, "changer", |state| state == "connected").await;
    changed(&mut events).await;

    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/mcp/changer/connect?directory={directory}"),
        Some(LAUNCHER),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "connected", "{body}");
    changed(&mut events).await;

    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/mcp/changer/disconnect?directory={directory}"),
        Some(LAUNCHER),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_for(address, "changer", |state| state == "disabled").await;
    changed(&mut events).await;

    // 一共三次，之后不再有。
    assert_no_event(&mut events, "mcp.tools.changed").await;
    serve.abort();
}

/// 把一个目录写成查询串里 `directory` 参数的值。
fn encoded_directory(directory: &std::path::Path) -> String {
    directory
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                format!("%{:02X}", u32::from(c))
            }
        })
        .collect()
}

/// 请求里带了项目目录时，项目里的服务器被读取并连接。
///
/// 服务进程的工作目录不一定是项目目录（TUI 共用的常驻服务在它自己的数据目录下运行），
/// 所以客户端在请求的 `directory` 里说明自己正在哪个目录下工作。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_with_a_directory_loads_the_servers_of_that_directory() {
    let fixture = Fixture::enter().await;
    let (address, serve) = start(&fixture).await;
    // 服务的工作目录里没有项目级的服务器。
    let (status, body) = request(address, "GET", "/api/v2/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !body
            .get("elsewhere")
            .is_some_and(|entry| entry["scope"] == "project"),
        "{body}"
    );

    // 另一个目录的 `.mcp.json` 里配置了一台服务器。
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join(".mcp.json"),
        json!({ "mcpServers": { "elsewhere": stdio_server("elsewhere")["config"].clone() } })
            .to_string(),
    )
    .unwrap();
    let path = format!(
        "/api/v2/mcp?directory={}",
        encoded_directory(project.path())
    );

    // TUI 调用接口时带上自己的目录：项目里的服务器被读取并连接。
    let mut listed = Value::Null;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (status, body) = request(address, "GET", &path, Some(LAUNCHER), None).await;
        assert_eq!(status, 200, "{body}");
        listed = body.get("elsewhere").cloned().unwrap_or(Value::Null);
        if listed["status"] == "connected" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the project server did not connect: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(listed["scope"], "project", "{listed}");
    // 配置文件的位置用正斜杠表示。
    assert_eq!(
        listed["configPath"],
        json!(
            project
                .path()
                .join(".mcp.json")
                .to_string_lossy()
                .replace('\\', "/")
        ),
        "{listed}"
    );

    // 之后不带目录的请求看到的也是这个目录的服务器。
    let (status, body) = request(address, "GET", "/api/v2/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["elsewhere"]["status"], "connected", "{body}");
    serve.abort();
}

/// 平时是一个空测试；带上环境变量时充当服务器，直到标准输入关闭。
#[test]
fn stdio_server_helper() {
    if std::env::var_os(SERVER_ENV).is_some() {
        serve();
    }
}

/// 最小的 MCP 服务器：只回应握手、工具清单和工具调用。
fn serve() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(method) = request["method"].as_str() else {
            continue;
        };
        let result = match method {
            "initialize" => json!({
                "protocolVersion": request["params"]["protocolVersion"],
                "capabilities": {},
                "serverInfo": { "name": "smoke-server", "version": "0.0.0" }
            }),
            "tools/list" => {
                let listed = json!({ "tools": [
                    { "name": "echo", "description": "Repeat the text", "inputSchema": { "type": "object" } },
                    { "name": "fail", "description": "Always fails", "inputSchema": { "type": "object" } },
                    { "name": "broken_schema", "description": "Uses unsupported keywords",
                      "inputSchema": { "type": "object", "minimum": 1_i32 } }
                ] });
                if std::env::var_os(QUESTION_ENV).is_some() {
                    // 接口测试里没有模型去调用工具，服务器在列出工具之后直接向客户端
                    // 发起一条问询，用它驱动问询的流程。
                    let question = json!({
                        "jsonrpc": "2.0",
                        "id": QUESTION_ID,
                        "method": "elicitation/create",
                        "params": {
                            "message": "Which city?",
                            "requestedSchema": {
                                "type": "object",
                                "properties": { "city": { "type": "string" } },
                                "required": ["city"]
                            }
                        }
                    });
                    use std::io::Write;
                    if writeln!(stdout, "{question}").is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
                listed
            }
            "tools/call" => json!({ "content": [{ "type": "text", "text": "ok" }] }),
            _ => continue,
        };
        let response = json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
        use std::io::Write;
        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}
