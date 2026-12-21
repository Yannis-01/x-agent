//! 通过真实 TCP socket 测试目录型 Agent 插件管理的各个端点。
//!
//! 与 `subagent_endpoints.rs` 的做法一致：以客户端的方式驱动真实的
//! `LocalService`，证明端点已经接入生产组合根并能正确讲线协议。
//!
//! 安装记录、市场缓存和用户设置都在用户主目录下，启动前把 `USERPROFILE` /
//! `HOME` 指向测试自己的临时目录，不触碰开发者机器上真实的 `~/.cac`。环境
//! 变量和当前目录是进程级状态，所以测试用同一把锁串行执行。

use core_bootstrap::LocalService;
use std::{
    future::pending,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "plugin-endpoints-fixture";
/// 带上这个环境变量时，本测试程序充当一台最小的 MCP 服务器。
const SERVER_ENV: &str = "CODEAGENT_PLUGIN_TEST_SERVER";
/// 充当服务器的测试在本程序里的名字。
const SERVER_TEST: &str = "stdio_server_helper";

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 服务运行期间 `USERPROFILE` / `HOME` 指向的临时目录。它必须比服务活得久，
/// 所以由调用方持有，直到服务停止。
struct IsolatedHome {
    /// 临时目录本身。持有它只是为了在服务停止前保持目录存在。
    _directory: tempfile::TempDir,
}

impl IsolatedHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        // SAFETY: 调用方持有 `SERIAL`，本二进制内没有其他线程在此刻读写环境变量；
        // 服务在 `drop` 之前已停止，不会读到被移除后的值。
        unsafe {
            std::env::set_var("USERPROFILE", directory.path());
            std::env::set_var("HOME", directory.path());
        }
        Self {
            _directory: directory,
        }
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        // SAFETY: 同上，仍在 `SERIAL` 的保护之内。
        unsafe {
            std::env::remove_var("USERPROFILE");
            std::env::remove_var("HOME");
        }
    }
}

/// 把当前目录切到临时目录：它是没有给出目录的请求所使用的项目目录。
struct ProjectDir {
    previous: PathBuf,
    _directory: tempfile::TempDir,
}

impl ProjectDir {
    fn enter() -> Self {
        let previous = std::env::current_dir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        // 当前目录同样是进程级状态；调用方持有 `SERIAL`。
        std::env::set_current_dir(directory.path()).unwrap();
        Self {
            previous,
            _directory: directory,
        }
    }
}

impl Drop for ProjectDir {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

/// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&serde_json::Value>,
) -> (u16, serde_json::Value) {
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
        serde_json::Value::Null
    } else {
        match serde_json::from_str(body) {
            Ok(json) => json,
            // 请求体不是合法的 JSON 时，Web 框架直接返回纯文本的 400，
            // 不经过处理函数。保留正文，调用方按状态码断言。
            Err(_) if status == 400 => serde_json::Value::String(body.to_owned()),
            Err(error) => panic!("invalid JSON `{body}`: {error}"),
        }
    };
    (status, json)
}

/// 一个正在运行、目录完全隔离的服务。字段按声明顺序 drop：先停止服务并恢复
/// 环境，最后才放行下一个测试。
struct Running {
    address: SocketAddr,
    /// 服务的运行任务。持有它只是为了在测试结束前保持服务运行。
    _serve: tokio::task::JoinHandle<std::io::Result<()>>,
    /// 本地市场 `team` 的原始目录。
    marketplace: PathBuf,
    _data: tempfile::TempDir,
    _marketplace: tempfile::TempDir,
    _project: ProjectDir,
    _home: IsolatedHome,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

async fn start(_serial: tokio::sync::MutexGuard<'static, ()>) -> Running {
    let home = IsolatedHome::new();
    let project = ProjectDir::enter();
    let marketplace = tempfile::tempdir().unwrap();
    let team = marketplace.path().join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{"name":"team","owner":{"name":"Platform"},"plugins":[
            {"name":"toolkit","version":"1.0.0","description":"The team toolkit"}
        ]}"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit","version":"1.0.0","description":"The team toolkit"}"#,
    );
    write(
        &team,
        "plugins/toolkit/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review changes\n---\nReview the changes.\n",
    );
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(service.serve_until(pending()));
    // 等监听器开始接受连接后再发第一个请求。
    for _ in 0_i32..50_i32 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20_u64)).await;
    }
    Running {
        address,
        _serve: serve,
        marketplace: team,
        _data: data,
        _marketplace: marketplace,
        _project: project,
        _home: home,
        _serial,
    }
}

async fn get(address: SocketAddr, path: &str) -> serde_json::Value {
    let (status, body) = request(address, "GET", path, Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "GET {path}: {body}");
    body
}

fn listed<'a>(plugins: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    plugins
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["id"] == id)
        .unwrap_or_else(|| panic!("{id} is listed: {plugins}"))
}

#[tokio::test]
async fn the_plugin_list_starts_with_the_builtin_plugins() {
    let server = start(SERIAL.lock().await).await;
    let plugins = get(server.address, "/api/v2/plugin").await;

    let plugins = plugins.as_array().unwrap();
    assert_eq!(plugins.len(), 12, "{plugins:?}");
    assert!(plugins.iter().all(|plugin| {
        plugin["isBuiltin"] == true
            && plugin["scope"] == "managed"
            && plugin["enabled"] == false
            && plugin["marketplaceName"].is_null()
    }));
    assert!(
        plugins
            .iter()
            .any(|plugin| plugin["id"] == "pyright-lsp@builtin")
    );

    let detail = get(server.address, "/api/v2/plugin/pyright-lsp@builtin").await;
    assert_eq!(detail["id"], "pyright-lsp@builtin");
    assert_eq!(detail["isBuiltin"], true);
    assert!(detail["components"]["skills"].is_array());
}

#[tokio::test]
async fn a_local_marketplace_and_its_plugins_are_managed_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let source = server.marketplace.to_string_lossy().replace('\\', "/");

    let (status, added) = request(
        address,
        "POST",
        "/api/v2/marketplaces",
        Some(LAUNCHER),
        Some(&serde_json::json!({"source": source})),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(added["success"], true);
    assert_eq!(added["marketplaceName"], "team");
    assert_eq!(added["alreadyMaterialized"], false);

    let marketplaces = get(address, "/api/v2/marketplaces").await;
    assert_eq!(marketplaces["success"], true);
    assert_eq!(marketplaces["total"], serde_json::json!(1.0_f64));
    assert_eq!(marketplaces["marketplaces"][0]["name"], "team");
    assert_eq!(
        marketplaces["marketplaces"][0]["source"]["source"],
        "directory"
    );

    let detail = get(address, "/api/v2/marketplaces/team").await;
    assert_eq!(detail["success"], true);
    assert_eq!(detail["marketplace"]["plugins"][0]["name"], "toolkit");

    let plugin = get(address, "/api/v2/marketplaces/team/plugins/toolkit").await;
    assert_eq!(plugin["plugin"]["source"]["source"], "directory");

    let (status, installed) = request(
        address,
        "POST",
        "/api/v2/plugin/add",
        Some(LAUNCHER),
        Some(&serde_json::json!({"pluginId": "toolkit", "marketplaceId": "team"})),
    )
    .await;
    assert_eq!(status, 200, "{installed}");
    assert_eq!(installed["success"], true);
    assert_eq!(installed["version"], "1.0.0");

    // 只写名称和写 `名称@市场` 都能定位到插件。
    for path in ["/api/v2/plugin/toolkit", "/api/v2/plugin/toolkit@team"] {
        let detail = get(address, path).await;
        assert_eq!(detail["id"], "toolkit@team");
        assert_eq!(detail["enabled"], true);
        assert_eq!(detail["scope"], "user");
        assert_eq!(detail["description"], "The team toolkit");
        assert_eq!(
            detail["components"]["skills"],
            serde_json::json!(["review"])
        );
    }
    let plugins = get(address, "/api/v2/plugin").await;
    assert_eq!(listed(&plugins, "toolkit@team")["enabled"], true);
    assert!(
        get(address, "/api/v2/plugin?builtin=true")
            .await
            .as_array()
            .unwrap()
            .iter()
            .all(|plugin| plugin["isBuiltin"] == true)
    );

    // 插件携带的技能经过技能目录提供给客户端，名称带插件的命名空间。
    let skills = get(address, "/api/v2/skill").await;
    assert!(
        skills
            .as_array()
            .unwrap()
            .iter()
            .any(|skill| skill["name"] == "toolkit:review")
    );

    // 启用与禁用：没有契约的路由，形状取自 TUI 的设计。
    let (status, disabled) = request(
        address,
        "POST",
        "/api/v2/plugin/enable",
        Some(LAUNCHER),
        Some(&serde_json::json!({"pluginId": "toolkit", "enabled": false})),
    )
    .await;
    assert_eq!(status, 200, "{disabled}");
    assert_eq!(disabled["success"], true);
    assert_eq!(disabled["scope"], "user");
    assert_eq!(
        listed(&get(address, "/api/v2/plugin").await, "toolkit@team")["enabled"],
        false
    );
    let skills = get(address, "/api/v2/skill").await;
    assert!(
        !skills
            .as_array()
            .unwrap()
            .iter()
            .any(|skill| skill["name"] == "toolkit:review")
    );

    let (status, toggled) = request(
        address,
        "PATCH",
        "/api/v2/marketplaces/team/auto-update",
        Some(LAUNCHER),
        Some(&serde_json::json!({"autoUpdate": true})),
    )
    .await;
    assert_eq!(status, 200, "{toggled}");
    let marketplaces = get(address, "/api/v2/marketplaces").await;
    assert_eq!(marketplaces["marketplaces"][0]["autoUpdate"], true);
    let (status, refreshed) = request(
        address,
        "POST",
        "/api/v2/marketplaces/team/refresh",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{refreshed}");

    let (status, removed) = request(
        address,
        "DELETE",
        "/api/v2/plugin/toolkit@team",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{removed}");
    assert_eq!(removed["success"], true);
    assert!(
        !get(address, "/api/v2/plugin")
            .await
            .as_array()
            .unwrap()
            .iter()
            .any(|plugin| plugin["id"] == "toolkit@team")
    );

    let (status, removed) = request(
        address,
        "DELETE",
        "/api/v2/marketplaces/team",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{removed}");
    let marketplaces = get(address, "/api/v2/marketplaces").await;
    assert_eq!(marketplaces["total"], serde_json::json!(0.0_f64));
}

#[tokio::test]
async fn requests_that_break_the_rules_are_rejected() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;

    for (method, path, body) in [
        ("GET", "/api/v1/session", None),
        ("GET", "/api/v2/permission", None),
        ("GET", "/api/v1/mcp", None),
        ("GET", "/api/v2/event", None),
        ("GET", "/api/v2/plugin", None),
        (
            "POST",
            "/api/v2/plugin/add",
            Some(serde_json::json!({"pluginId": "toolkit"})),
        ),
    ] {
        let (status, response) = request(address, method, path, None, body.as_ref()).await;
        assert_eq!(status, 401, "{method} {path}: {response}");
        assert_eq!(
            response["error"],
            serde_json::json!({
                "code": "unauthorized",
                "error_code": "auth.invalid_request",
                "message": "Missing authentication token"
            }),
            "{method} {path}"
        );
    }

    for (method, path, body, status, code) in [
        (
            "POST",
            "/api/v2/marketplaces",
            Some(serde_json::json!({"source": "owner/repo"})),
            400,
            "unsupported",
        ),
        (
            "POST",
            "/api/v2/plugin/add",
            Some(serde_json::json!({"pluginId": "missing"})),
            404,
            "not_found",
        ),
        (
            "POST",
            "/api/v2/plugin/add",
            Some(serde_json::json!({"pluginId": "toolkit", "workspace": "ws"})),
            400,
            "validation",
        ),
        (
            "POST",
            "/api/v2/plugin/add",
            Some(serde_json::json!({"pluginId": "toolkit", "scope": "additional"})),
            400,
            "validation",
        ),
        (
            "GET",
            "/api/v2/plugin/missing@nowhere",
            None,
            404,
            "not_found",
        ),
    ] {
        let (actual, response) =
            request(address, method, path, Some(LAUNCHER), body.as_ref()).await;
        assert_eq!(actual, status, "{method} {path}: {response}");
        assert_eq!(
            response["error"]["error_code"], code,
            "{method} {path}: {response}"
        );
    }
}

/// 插件携带的 MCP 服务器登记到 MCP 客户端：服务器名带插件前缀，只在运行时
/// 保存，工具进入 MCP 的工具清单；插件被禁用或卸载后服务器消失。
#[tokio::test]
async fn a_plugin_brings_its_mcp_servers_to_the_mcp_client() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    // 插件根目录的 `.mcp.json` 启动本测试程序的一个副本作为服务器。
    let config = serde_json::json!({
        "helper": {
            "command": std::env::current_exe().unwrap().to_string_lossy(),
            "args": ["--exact", SERVER_TEST, "--nocapture"],
            "env": { SERVER_ENV: "1" }
        }
    });
    std::fs::write(
        server
            .marketplace
            .join("plugins")
            .join("toolkit")
            .join(".mcp.json"),
        config.to_string(),
    )
    .unwrap();
    let source = server.marketplace.to_string_lossy().replace('\\', "/");
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/marketplaces",
        Some(LAUNCHER),
        Some(&serde_json::json!({"source": source})),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = request(
        address,
        "POST",
        "/api/v2/plugin/add",
        Some(LAUNCHER),
        Some(&serde_json::json!({"pluginId": "toolkit"})),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    // 服务器以 `plugin:插件名:服务器名` 出现在 MCP 的状态里，并完成连接。
    let entry = wait_for_server(address, "plugin:toolkit:helper", true).await;
    assert_eq!(entry["status"], "connected", "{entry}");
    assert_eq!(entry["transport"], "stdio");
    assert!(
        entry.get("configPath").is_none(),
        "a plugin server is not stored in a settings file: {entry}"
    );
    let tools: Vec<&str> = entry["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["echo"]);

    // 插件详情用登记后的名称列出服务器。
    let detail = get(address, "/api/v2/plugin/toolkit").await;
    assert_eq!(
        detail["mcpServers"],
        serde_json::json!(["plugin:toolkit:helper"])
    );
    assert!(detail["errors"].is_null(), "{detail}");

    // 禁用插件后服务器被移除，工具随之注销；重新启用后恢复。
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/plugin/enable",
        Some(LAUNCHER),
        Some(&serde_json::json!({"pluginId": "toolkit", "enabled": false})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_for_server(address, "plugin:toolkit:helper", false).await;
    let (status, body) = request(
        address,
        "POST",
        "/api/v2/plugin/enable",
        Some(LAUNCHER),
        Some(&serde_json::json!({"pluginId": "toolkit", "enabled": true})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_for_server(address, "plugin:toolkit:helper", true).await;

    // 卸载插件后服务器不再出现。
    let (status, body) = request(
        address,
        "DELETE",
        "/api/v2/plugin/toolkit",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_for_server(address, "plugin:toolkit:helper", false).await;
}

/// 等到 MCP 的状态里出现（或者不再有）`name` 这台服务器，返回它最后一次的状态。
async fn wait_for_server(address: SocketAddr, name: &str, present: bool) -> serde_json::Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let servers = get(address, "/api/v2/mcp").await;
        let entry = servers.get(name).cloned();
        if entry.is_some() == present {
            return entry.unwrap_or(serde_json::Value::Null);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{name} did not settle: {servers}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(method) = request["method"].as_str() else {
            continue;
        };
        let result = match method {
            "initialize" => serde_json::json!({
                "protocolVersion": request["params"]["protocolVersion"],
                "capabilities": {},
                "serverInfo": { "name": "plugin-server", "version": "0.0.0" }
            }),
            "tools/list" => serde_json::json!({ "tools": [
                { "name": "echo", "description": "Repeat the text", "inputSchema": { "type": "object" } }
            ] }),
            "tools/call" => serde_json::json!({ "content": [{ "type": "text", "text": "ok" }] }),
            _ => continue,
        };
        let response =
            serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}
