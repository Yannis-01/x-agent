//! 通过真实 TCP socket 测试 `server.reload` 在生产组合根上的结果。
//!
//! Bootstrap 只派发 `server.reload.requested` 并汇总订阅者的结果；技能、命令、
//! 子代理、MCP 和插件管理五个插件各自订阅。本套件以客户端的方式驱动真实的
//! `LocalService`，确认五个类型都由各自的插件应答，结果与磁盘上的资产一致，
//! 并且没有订阅者的 `extensions` 如实记为失败。
//!
//! 服务从 `USERPROFILE` / `HOME` 推导用户级目录，从当前目录推导项目级目录，
//! 所以启动前把三者都指向测试自己的临时目录。环境变量和当前目录是进程级
//! 状态，本文件里的测试用同一把锁串行执行。

use core_bootstrap::LocalService;
use serde_json::{Value, json};
use std::future::pending;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const TOKEN: &str = "server-reload-test";
const DEADLINE: Duration = Duration::from_secs(20);

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(address: SocketAddr, path: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAuthorization: Bearer \
         {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(
        Duration::from_secs(30),
        socket.read_to_string(&mut response),
    )
    .await
    .expect("server did not answer within 30s")
    .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json =
        serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON `{body}`: {error}"));
    (status, json)
}

/// 发送一个不带请求体的 GET 请求，返回状态码和 JSON 正文。
async fn get(address: SocketAddr, path: &str) -> (u16, Value) {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAuthorization: Bearer \
         {TOKEN}\r\n\r\n"
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(
        Duration::from_secs(30),
        socket.read_to_string(&mut response),
    )
    .await
    .expect("server did not answer within 30s")
    .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json =
        serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON `{body}`: {error}"));
    (status, json)
}

/// 环境变量与当前目录的隔离。Rust 按字段声明顺序 drop，所以恢复环境的
/// 字段放在持有锁的字段之前。
struct Fixture {
    _data: tempfile::TempDir,
    home: tempfile::TempDir,
    _project: tempfile::TempDir,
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
            home,
            _project: project,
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

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// 用户级的一份技能；`body` 为空时正文为空白，加载时被跳过。
fn write_skill(home: &Path, name: &str, body: &str) {
    write(
        &home.join(".cac").join("skills").join(name).join("SKILL.md"),
        &format!("---\nname: {name}\ndescription: {name} description\n---\n{body}\n"),
    );
}

fn write_command(home: &Path, name: &str, body: &str) {
    write(
        &home
            .join(".cac")
            .join("commands")
            .join(format!("{name}.md")),
        &format!("---\ndescription: {name} description\n---\n{body}\n"),
    );
}

fn write_agent(home: &Path, name: &str) {
    write(
        &home.join(".cac").join("agents").join(format!("{name}.md")),
        &format!("---\nname: {name}\ndescription: {name} description\n---\nYou are {name}.\n"),
    );
}

async fn start(fixture: &Fixture) -> SocketAddr {
    let data = fixture._data.path().to_path_buf();
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    tokio::spawn(service.serve_until(pending()));
    for _ in 0_i32..50_i32 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    address
}

async fn reload(address: SocketAddr, version: &str, types: Value) -> (u16, Value) {
    request(
        address,
        &format!("/api/{version}/server/reload"),
        &json!({ "types": types }),
    )
    .await
}

#[tokio::test]
async fn our_five_types_are_answered_by_their_plugins() {
    let fixture = Fixture::enter().await;
    let home = fixture.home.path().to_path_buf();
    write_skill(&home, "sc-reload", "Reload with care.");
    write_command(&home, "sc-reload", "Reload.");
    write_agent(&home, "sc-reload");
    let address = start(&fixture).await;

    for version in ["v1", "v2"] {
        let (status, body) = reload(
            address,
            version,
            json!(["skills", "commands", "agents", "mcp", "plugins"]),
        )
        .await;
        assert_eq!(status, 200, "{version}: {body}");
        let results = &body["results"];
        // 隔离的主目录里只有测试写入的资产；MCP 没有服务器，插件没有安装。
        assert_eq!(results["skills"]["success"], 1, "{version}: {body}");
        assert_eq!(results["commands"]["success"], 1, "{version}: {body}");
        assert_eq!(results["agents"]["success"], 1, "{version}: {body}");
        for kind in ["skills", "commands", "agents", "mcp", "plugins"] {
            assert_eq!(results[kind]["failed"], 0, "{version} {kind}: {body}");
            assert!(results[kind]["errors"].as_array().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn a_candidate_that_cannot_be_loaded_is_reported_as_a_failure() {
    let fixture = Fixture::enter().await;
    let home = fixture.home.path().to_path_buf();
    write_skill(&home, "sc-reload", "Reload with care.");
    write_command(&home, "sc-reload", "Reload.");
    let address = start(&fixture).await;

    // 服务启动之后才出现、并且加载不了的资产：重载把它们报告出来。
    write_skill(&home, "sc-broken", "   ");
    write_command(&home, "sc-broken", "");
    let (status, body) = reload(address, "v2", json!(["skills", "commands"])).await;
    assert_eq!(status, 207, "{body}");
    assert_eq!(body["results"]["skills"]["success"], 1, "{body}");
    assert_eq!(body["results"]["skills"]["failed"], 1, "{body}");
    assert_eq!(
        body["results"]["skills"]["errors"],
        json!(["sc-broken could not be loaded: missing_frontmatter"]),
        "{body}"
    );
    assert_eq!(body["results"]["commands"]["success"], 1, "{body}");
    assert_eq!(body["results"]["commands"]["failed"], 1, "{body}");
    assert_eq!(
        body["results"]["commands"]["errors"],
        json!(["sc-broken could not be loaded: missing_frontmatter"]),
        "{body}"
    );

    // 修好之后重载恢复为全部成功。
    write_skill(&home, "sc-broken", "Fixed.");
    write_command(&home, "sc-broken", "Fixed.");
    let (status, body) = reload(address, "v2", json!(["skills", "commands"])).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["results"]["skills"]["success"], 2, "{body}");
    assert_eq!(body["results"]["commands"]["success"], 2, "{body}");
}

#[tokio::test]
async fn a_type_without_a_participant_is_reported_as_unavailable() {
    let fixture = Fixture::enter().await;
    let home = fixture.home.path().to_path_buf();
    write_skill(&home, "sc-reload", "Reload with care.");
    let address = start(&fixture).await;

    // `extensions` 是 TypeScript 扩展运行时，Rust 侧没有对应的订阅者。
    let (status, body) = reload(address, "v2", json!(["extensions"])).await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(body["results"]["extensions"]["failed"], 1, "{body}");
    assert_eq!(
        body["results"]["extensions"]["errors"],
        json!(["reload participant unavailable: extensions"]),
        "{body}"
    );

    // 缺省请求全部类型：其余五个成功，所以整体是部分成功。转发层按成功数和
    // 失败数判断整体状态，所以这里要有一份可以重载的资产。
    let (status, body) = request(address, "/api/v2/server/reload", &json!({})).await;
    assert_eq!(status, 207, "{body}");
    for kind in ["skills", "commands", "agents", "mcp", "plugins"] {
        assert_eq!(body["results"][kind]["failed"], 0, "{kind}: {body}");
    }
}

/// 打开全局事件流，等到响应头到达后返回，此时订阅已经生效。
async fn connect_sse(address: SocketAddr, path: &str) -> (TcpStream, Vec<u8>) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let message = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {TOKEN}\r\nAccept: \
             text/event-stream\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "SSE stream closed before headers");
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(headers_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buffer[..headers_end]).to_string();
                assert!(
                    headers.starts_with("HTTP/1.1 200"),
                    "SSE stream rejected: {headers}"
                );
                return (stream, buffer[headers_end + 4..].to_vec());
            }
        }
    })
    .await
    .expect("the global event stream did not open")
}

/// 读取下一条 `event` 为 `expected` 的消息帧。全局流里的消息把载荷包在
/// `payload` 里。
async fn read_event(stream: &mut TcpStream, buffer: &mut Vec<u8>, expected: &str) -> Value {
    timeout(DEADLINE, async {
        let mut chunk = [0_u8; 4096];
        loop {
            let text = String::from_utf8_lossy(buffer);
            for frame in text.split("\n\n") {
                if !frame
                    .lines()
                    .any(|line| line == format!("event: {expected}"))
                {
                    continue;
                }
                let Some(data) = frame.lines().find_map(|line| line.strip_prefix("data: ")) else {
                    continue;
                };
                let value: Value = serde_json::from_str(data).expect("SSE data must be JSON");
                let payload = value
                    .get("payload")
                    .cloned()
                    .unwrap_or_else(|| value.clone());
                if payload["type"] == expected {
                    return payload;
                }
            }
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "SSE stream closed before {expected}");
            buffer.extend_from_slice(&chunk[..read]);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("SSE did not deliver {expected}"))
}

#[tokio::test]
async fn reload_publishes_server_reloaded_with_the_results_of_our_plugins() {
    let fixture = Fixture::enter().await;
    let home = fixture.home.path().to_path_buf();
    write_skill(&home, "sc-reload", "Reload with care.");
    let address = start(&fixture).await;
    let (mut stream, mut buffer) = connect_sse(address, "/api/v1/global/event").await;

    let (status, body) = reload(address, "v2", json!(["skills"])).await;
    assert_eq!(status, 200, "{body}");
    let event = read_event(&mut stream, &mut buffer, "server.reloaded").await;

    assert_eq!(event["properties"]["types"], json!(["skills"]), "{event}");
    assert_eq!(
        event["properties"]["results"]["skills"]["success"], body["results"]["skills"]["success"],
        "{event}"
    );
}

#[tokio::test]
async fn the_reload_slash_command_reloads_through_the_registry() {
    let fixture = Fixture::enter().await;
    let home = fixture.home.path().to_path_buf();
    write_skill(&home, "sc-reload", "Reload with care.");
    let address = start(&fixture).await;

    // `/reload` 是注册表自带的命令，出现在斜杠命令的列表里。
    let (status, listed) = get(address, "/api/v2/slash-command").await;
    assert_eq!(status, 200, "{listed}");
    let reload = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "reload")
        .expect("/reload is listed");
    assert!(
        reload["description"]
            .as_str()
            .unwrap()
            .contains("scope=user|project|all"),
        "{reload}"
    );

    // 执行的结果是直接展示给用户的文本，不提交给模型。
    for version in ["v1", "v2"] {
        let (status, body) = request(
            address,
            &format!("/api/{version}/slash-command/execute"),
            &json!({ "line": "/reload skills" }),
        )
        .await;
        assert_eq!(status, 200, "{version}: {body}");
        assert_eq!(body["type"], "text", "{version}: {body}");
        assert_eq!(
            body["content"],
            json!("已重载 1 个类型（作用域：all）。\n- skills：成功 1"),
            "{version}: {body}"
        );
    }

    // 参数不合法时，按命令的参数错误返回。
    let (status, body) = request(
        address,
        "/api/v2/slash-command/execute",
        &json!({ "line": "/reload bogus" }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request", "{body}");
}
