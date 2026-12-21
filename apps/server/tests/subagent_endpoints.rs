//! 通过真实 TCP socket 测试子代理定义的读端点和写端点。
//!
//! 与 `skill_command_endpoints.rs` 的做法一致：以客户端的方式驱动真实的
//! `LocalService`，证明端点已经接入生产组合根并能正确讲线协议。
//!
//! 用户级的定义目录从 `USERPROFILE` / `HOME` 推导，项目级目录来自当前工作
//! 目录。启动前把这三者指向测试自己的临时目录，不触碰开发者机器上真实的
//! `~/.cac` 和项目。环境变量和当前目录是进程级状态，所以测试用同一把锁串行执行。

use core_bootstrap::LocalService;
use std::{future::pending, net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "subagent-endpoints-fixture";

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 服务运行期间 `USERPROFILE` / `HOME` 指向的临时目录。它必须比服务活得久，
/// 所以由调用方持有，直到服务停止。
struct IsolatedHome {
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

/// 把当前目录切到临时目录，使 `<cwd>/.cac/agents` 落在夹具里。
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
    timeout(Duration::from_secs(5), socket.read_to_string(&mut response))
        .await
        .expect("server did not answer within 5s")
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
    serve: tokio::task::JoinHandle<std::io::Result<()>>,
    _data: tempfile::TempDir,
    _project: ProjectDir,
    _home: IsolatedHome,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Running {
    fn user_agents_dir(&self) -> PathBuf {
        self._data.path().join("agents")
    }
}

fn write_agent(root: &std::path::Path, file: &str, definition: &str) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join(file), definition).unwrap();
}

async fn start(_serial: tokio::sync::MutexGuard<'static, ()>) -> Running {
    let home = IsolatedHome::new();
    let project = ProjectDir::enter();
    let data = tempfile::tempdir().unwrap();
    // 用户级和项目级各放一份定义；项目级那份与用户级同名，用来确认裁决结果。
    write_agent(
        &data.path().join("agents"),
        "deployer.md",
        "---\nname: deployer\ndescription: Deploys the service\ntools: [Bash]\nmodel: \
         provider-a/model-x\nmaxTurns: 12\npermissionMode: plan\n---\nYou deploy services.\n",
    );
    write_agent(
        &data.path().join("agents"),
        "reviewer.md",
        "---\nname: reviewer\n---\nYou review changes.\n",
    );
    write_agent(
        &project._directory.path().join(".cac").join("agents"),
        "reviewer.md",
        "---\nname: reviewer\ndescription: Reviews project changes\n---\nYou review the \
         project's changes.\n",
    );
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(service.serve_until(pending()));
    // 等监听器开始接受连接后再发第一个请求。
    for _ in 0..50 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Running {
        address,
        serve,
        _data: data,
        _project: project,
        _home: home,
        _serial,
    }
}

fn listed<'a>(agents: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    agents
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["name"] == name)
        .unwrap_or_else(|| panic!("{name} is listed: {agents}"))
}

#[tokio::test]
async fn agent_list_and_detail_follow_the_openapi_shape_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;

    // 两个版本声明的是同一个列表操作，返回数组本身。
    for path in ["/api/v1/agent", "/api/v2/agent"] {
        let (status, agents) = request(address, "GET", path, Some(LAUNCHER), None).await;
        assert_eq!(status, 200, "{path}: {agents}");
        assert!(agents.is_array(), "{path}: {agents}");

        // 内置子代理来自常量定义，只读。
        let builtin = listed(&agents, "general-purpose");
        assert_eq!(builtin["source"], "built-in");
        assert_eq!(builtin["mode"], "subagent");
        assert!(
            builtin["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );

        // 用户级定义：frontmatter 的字段按线协议的名称输出。
        let deployer = listed(&agents, "deployer");
        assert_eq!(deployer["source"], "userSettings");
        assert_eq!(deployer["description"], "Deploys the service");
        assert_eq!(deployer["tools"], serde_json::json!(["Bash"]));
        assert_eq!(deployer["model"]["providerID"], "provider-a");
        assert_eq!(deployer["model"]["modelID"], "model-x");
        assert_eq!(deployer["steps"], 12.0);
        assert_eq!(deployer["permissionMode"], "plan");

        // 同名定义只出现一次，并且项目级覆盖用户级。
        let reviewer = listed(&agents, "reviewer");
        assert_eq!(reviewer["source"], "projectSettings");
        assert_eq!(
            agents
                .as_array()
                .unwrap()
                .iter()
                .filter(|agent| agent["name"] == "reviewer")
                .count(),
            1
        );

        // 列表里不携带系统提示。
        assert!(deployer.get("prompt").is_none(), "{deployer}");
    }

    // 详情：`{ success, message, data }`，带上系统提示和文件位置。
    let (status, detail) = request(
        address,
        "GET",
        "/api/v2/agent/deployer/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["success"], true);
    let data = &detail["data"];
    assert_eq!(data["name"], "deployer");
    assert_eq!(data["source"], "userSettings");
    assert_eq!(data["systemPrompt"], "You deploy services.");
    assert_eq!(data["filePath"], "deployer.md");
    assert!(
        data["baseDir"].as_str().unwrap().ends_with("/agents"),
        "{}",
        data["baseDir"]
    );
    assert_eq!(data["resolvedTools"]["hasWildcard"], false);
    assert_eq!(
        data["resolvedTools"]["validTools"],
        serde_json::json!(["Bash"])
    );
    assert_eq!(data["disallowedTools"], serde_json::json!([]));
    assert_eq!(data["modelDisplay"], "provider-a/model-x");
    assert_eq!(data["initialPrompt"], "");

    // 内置定义的详情：契约规定它的位置显示为 `Built-in`。
    let (status, builtin) = request(
        address,
        "GET",
        "/api/v2/agent/general-purpose/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{builtin}");
    assert_eq!(builtin["data"]["filePath"], "Built-in");
    assert_eq!(builtin["data"]["resolvedTools"]["hasWildcard"], true);
    assert!(
        builtin["data"]["systemPrompt"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );

    // 不存在的定义返回 404 和稳定的错误码。
    let (status, missing) = request(
        address,
        "GET",
        "/api/v2/agent/does-not-exist/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 404, "{missing}");
    assert_eq!(missing["error"]["code"], "not_found");

    server.serve.abort();
}

#[tokio::test]
async fn agent_endpoints_reject_a_missing_or_wrong_token_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    for (method, path) in [
        ("GET", "/api/v1/agent"),
        ("GET", "/api/v2/agent"),
        ("GET", "/api/v2/agent/general-purpose/detail"),
        ("POST", "/api/v2/agent/create"),
        ("POST", "/api/v2/agent/update"),
        ("POST", "/api/v2/agent/delete"),
    ] {
        let body = serde_json::json!({});
        let (status, _) = request(address, method, path, None, Some(&body)).await;
        assert_eq!(status, 401, "{method} {path} without token");
        let (status, _) = request(address, method, path, Some("not-the-token"), Some(&body)).await;
        assert_eq!(status, 401, "{method} {path} with wrong token");
    }
    server.serve.abort();
}

/// 带有效 token 发出一次写请求。
async fn post(
    address: SocketAddr,
    path: &str,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    request(address, "POST", path, Some(LAUNCHER), Some(&body)).await
}

fn user_files(server: &Running) -> Vec<String> {
    let mut files: Vec<_> = std::fs::read_dir(server.user_agents_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    files
}

/// 从市场安装不属于定义文件的管理，没有提供这个接口。
#[tokio::test]
async fn installing_from_the_market_is_not_provided() {
    let server = start(SERIAL.lock().await).await;
    let (status, response) = post(
        server.address,
        "/api/v2/agent/add",
        serde_json::json!({"agentId": "some-agent"}),
    )
    .await;
    assert!(
        status == 404 || status == 405,
        "POST /api/v2/agent/add must not be provided, got {status}: {response}"
    );
    server.serve.abort();
}

/// 新建、修改和删除本地定义文件的完整流程。
#[tokio::test]
async fn definitions_can_be_created_updated_and_deleted_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let definition = serde_json::json!({
        "agentType": "tester",
        "description": "Runs the tests",
        "systemPrompt": "You run the tests.",
        "tools": ["Bash"],
        "model": "provider-a/model-x",
        "color": "green",
    });

    // 省略 scope 时写入用户级目录；回执带出文件的位置。
    let (status, created) = post(address, "/api/v2/agent/create", definition.clone()).await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["success"], true);
    assert_eq!(created["agentType"], "tester");
    assert!(
        created["filePath"]
            .as_str()
            .unwrap()
            .ends_with("/agents/tester.md"),
        "{}",
        created["filePath"]
    );
    let file = server.user_agents_dir().join("tester.md");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "---\nname: tester\ndescription: Runs the tests\ntools: [Bash]\n\
         model: provider-a/model-x\ncolor: green\n---\nYou run the tests.\n"
    );
    // 新建的定义立即可见，字段按线协议的名称输出。
    let (_, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    let tester = listed(&agents, "tester");
    assert_eq!(tester["source"], "userSettings");
    assert_eq!(tester["tools"], serde_json::json!(["Bash"]));
    assert_eq!(tester["model"]["providerID"], "provider-a");
    assert_eq!(tester["model"]["modelID"], "model-x");
    assert_eq!(tester["color"], "green");

    // 同名定义已经存在时返回冲突，已有的文件不被覆盖。
    let (status, conflict) = post(address, "/api/v2/agent/create", definition.clone()).await;
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["error"]["code"], "conflict");
    // 与内置定义同名也不允许：内置定义优先于任何文件。
    let mut builtin = definition.clone();
    builtin["agentType"] = "general-purpose".into();
    let (status, response) = post(address, "/api/v2/agent/create", builtin).await;
    assert_eq!(status, 409, "{response}");
    // 名称不合法，或者请求了没有对应目录的作用域。
    let mut invalid = definition.clone();
    invalid["agentType"] = "Bad Name".into();
    let (status, response) = post(address, "/api/v2/agent/create", invalid).await;
    assert_eq!(status, 400, "{response}");
    assert_eq!(response["error"]["code"], "invalid_request");
    for scope in ["local", "additional"] {
        let mut unsupported = definition.clone();
        unsupported["agentType"] = "elsewhere".into();
        unsupported["scope"] = scope.into();
        let (status, response) = post(address, "/api/v2/agent/create", unsupported).await;
        assert_eq!(status, 400, "scope {scope}: {response}");
    }
    // 被拒绝的请求没有留下文件。
    assert_eq!(
        user_files(&server),
        ["deployer.md", "reviewer.md", "tester.md"]
    );

    // 修改只改写给出的字段；空字符串表示清空。
    let (status, updated) = post(
        address,
        "/api/v2/agent/update",
        serde_json::json!({
            "agentType": "tester",
            "source": "userSettings",
            "description": "Runs all the tests",
            "model": "",
        }),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["success"], true);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "---\nname: tester\ndescription: Runs all the tests\ntools: [Bash]\n\
         color: green\n---\nYou run the tests.\n"
    );
    let (_, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    let tester = listed(&agents, "tester");
    assert_eq!(tester["description"], "Runs all the tests");
    assert!(tester.get("model").is_none(), "{tester}");

    // 指定的目录里没有这份定义时返回 404。内置定义不在任何目录里，
    // 所以不能通过文件接口修改它。
    let mut missing = serde_json::json!({"source": "userSettings", "description": "Changed"});
    missing["agentType"] = "does-not-exist".into();
    let (status, response) = post(address, "/api/v2/agent/update", missing).await;
    assert_eq!(status, 404, "{response}");
    let mut builtin = serde_json::json!({"source": "userSettings", "description": "Changed"});
    builtin["agentType"] = "general-purpose".into();
    let (status, response) = post(address, "/api/v2/agent/update", builtin).await;
    assert_eq!(status, 404, "{response}");

    // 删除指定目录里的定义文件。
    let (status, deleted) = post(
        address,
        "/api/v2/agent/delete",
        serde_json::json!({"agentType": "tester", "source": "userSettings"}),
    )
    .await;
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(deleted["success"], true);
    assert_eq!(deleted["agentType"], "tester");
    assert_eq!(deleted["source"], "userSettings");
    assert_eq!(deleted["scope"], "user");
    assert_eq!(deleted["fileDeleted"], true);
    assert_eq!(deleted["disabledWritten"], false);
    assert!(!file.exists());
    let (_, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    assert!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| agent["name"] != "tester")
    );
    // 再删一次如实报告未找到；内置定义不能通过文件接口删除。
    let again = serde_json::json!({"agentType": "tester", "source": "userSettings"});
    let (status, response) = post(address, "/api/v2/agent/delete", again).await;
    assert_eq!(status, 404, "{response}");
    let builtin = serde_json::json!({"agentType": "general-purpose", "source": "userSettings"});
    let (status, response) = post(address, "/api/v2/agent/delete", builtin).await;
    assert_eq!(status, 404, "{response}");
    let (_, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    listed(&agents, "general-purpose");

    // 没有请求体，或者请求体不符合契约时，返回带错误码的 400，而不是框架的
    // 纯文本错误。
    let (status, response) = request(
        address,
        "POST",
        "/api/v2/agent/create",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 400, "{response}");
    assert_eq!(response["error"]["code"], "invalid_request");
    let mut unexpected = definition.clone();
    unexpected["unexpected"] = 1.into();
    let (status, response) = post(address, "/api/v2/agent/create", unexpected).await;
    assert_eq!(status, 400, "{response}");
    assert_eq!(response["error"]["code"], "invalid_request");
    assert_eq!(user_files(&server), ["deployer.md", "reviewer.md"]);
    server.serve.abort();
}

/// 列表和详情按请求里的 `directory` 读取那个项目目录下的定义；没有给出时读取
/// 服务的工作目录。内置、插件和用户级的定义与目录无关，始终返回。
#[tokio::test]
async fn list_and_detail_read_project_definitions_from_the_requested_directory() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;

    // 不带目录：服务的工作目录里有一份项目级的 `reviewer`，它覆盖用户级的同名定义。
    let (status, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{agents}");
    let reviewer = listed(&agents, "reviewer");
    assert_eq!(reviewer["source"], "projectSettings");
    assert_eq!(reviewer["description"], "Reviews project changes");

    // 另一个项目目录里有一份新的定义，没有项目级的 `reviewer`。
    let other = server._data.path().join("other-project");
    write_agent(
        &other.join(".cac").join("agents"),
        "auditor.md",
        "---\nname: auditor\ndescription: Audits another project\n---\nYou audit.\n",
    );
    let scoped = format!("/api/v2/agent?directory={}", other.display());
    let (status, agents) = request(address, "GET", &scoped, Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{agents}");
    // 那个目录里没有项目级的 `reviewer`，胜出的是用户级的那一份。
    assert_eq!(listed(&agents, "reviewer")["source"], "userSettings");
    let auditor = listed(&agents, "auditor");
    assert_eq!(auditor["source"], "projectSettings");
    assert_eq!(auditor["description"], "Audits another project");
    // 内置定义与目录无关，照常列出。
    listed(&agents, "general-purpose");

    // 详情同样按目录读取。
    let detail = format!("/api/v2/agent/auditor/detail?directory={}", other.display());
    let (status, detail) = request(address, "GET", &detail, Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["data"]["systemPrompt"], "You audit.");
    let reviewer = format!(
        "/api/v2/agent/reviewer/detail?directory={}",
        other.display()
    );
    let (status, reviewer) = request(address, "GET", &reviewer, Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{reviewer}");
    assert_eq!(reviewer["data"]["source"], "userSettings");

    // 不带目录的请求看不到那个项目里的定义。
    let (status, missing) = request(
        address,
        "GET",
        "/api/v2/agent/auditor/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 404, "{missing}");

    // `workspace` 无法解析成目录：只给出它而没有给出 `directory` 时返回 400。
    for path in [
        "/api/v2/agent?workspace=workspace-1".to_owned(),
        "/api/v1/agent?workspace=workspace-1".to_owned(),
        "/api/v2/agent/auditor/detail?workspace=workspace-1".to_owned(),
    ] {
        let (status, response) = request(address, "GET", &path, Some(LAUNCHER), None).await;
        assert_eq!(status, 400, "{path}: {response}");
        assert_eq!(
            response["error"]["code"], "invalid_request",
            "{path}: {response}"
        );
    }
    server.serve.abort();
}

/// 项目级目录取自请求里的 `directory`：省略时是服务的工作目录，给出时就是那个
/// 目录。只给出 `workspace` 而没有给出 `directory` 时返回 400，不写入任何文件。
#[tokio::test]
async fn project_scope_writes_into_the_directory_of_the_request() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let working_directory = std::env::current_dir().unwrap();
    let other = server._data.path().join("other-project");
    let mut definition = serde_json::json!({
        "agentType": "project-reviewer",
        "description": "Reviews this project",
        "systemPrompt": "You review this project.",
        "scope": "project",
        "directory": working_directory.to_string_lossy(),
    });

    // 目录与请求里给出的一致时，文件写进那个目录。
    let (status, created) = post(address, "/api/v2/agent/create", definition.clone()).await;
    assert_eq!(status, 200, "{created}");
    let file = working_directory
        .join(".cac")
        .join("agents")
        .join("project-reviewer.md");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "---\nname: project-reviewer\ndescription: Reviews this project\n---\n\
         You review this project.\n"
    );
    let (_, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    assert_eq!(
        listed(&agents, "project-reviewer")["source"],
        "projectSettings"
    );

    // 只给出 `workspace` 时拒绝，不写入任何文件。
    // 契约类型不接受值为 `null` 的字段，省略字段就是把键删掉。
    definition["agentType"] = "elsewhere".into();
    definition.as_object_mut().unwrap().remove("directory");
    definition["workspace"] = "workspace-1".into();
    let (status, response) = post(address, "/api/v2/agent/create", definition.clone()).await;
    assert_eq!(status, 400, "{response}");
    assert_eq!(response["error"]["code"], "invalid_request");
    assert_eq!(user_files(&server), ["deployer.md", "reviewer.md"]);
    assert!(
        !other
            .join(".cac")
            .join("agents")
            .join("elsewhere.md")
            .exists()
    );

    // `directory` 优先于 `workspace`：两者都给出时写入 `directory` 指向的目录。
    definition["directory"] = other.to_string_lossy().into_owned().into();
    let (status, created) = post(address, "/api/v2/agent/create", definition.clone()).await;
    assert_eq!(status, 200, "{created}");
    let elsewhere = other.join(".cac").join("agents").join("elsewhere.md");
    assert!(elsewhere.is_file(), "{}", elsewhere.display());
    // 不带目录的列表里没有它，带上目录才有。
    let (_, agents) = request(address, "GET", "/api/v2/agent", Some(LAUNCHER), None).await;
    assert!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| agent["name"] != "elsewhere")
    );
    let scoped = format!("/api/v2/agent?directory={}", other.display());
    let (_, agents) = request(address, "GET", &scoped, Some(LAUNCHER), None).await;
    assert_eq!(listed(&agents, "elsewhere")["source"], "projectSettings");

    // 修改和删除同样按目录：不带目录时找不到那个目录里的定义，带上目录才可以。
    let mut update = serde_json::json!({
        "agentType": "elsewhere",
        "source": "projectSettings",
        "description": "Still reviewing",
    });
    let (status, response) = post(address, "/api/v2/agent/update", update.clone()).await;
    assert_eq!(status, 404, "{response}");
    update["directory"] = other.to_string_lossy().into_owned().into();
    let (status, response) = post(address, "/api/v2/agent/update", update).await;
    assert_eq!(status, 200, "{response}");
    assert!(
        std::fs::read_to_string(&elsewhere)
            .unwrap()
            .contains("description: Still reviewing")
    );
    // 删除的目录是查询参数，不在请求体里。
    let delete = serde_json::json!({"agentType": "elsewhere", "source": "projectSettings"});
    let (status, response) = post(address, "/api/v2/agent/delete", delete.clone()).await;
    assert_eq!(status, 404, "{response}");
    let scoped = format!("/api/v2/agent/delete?directory={}", other.display());
    let (status, deleted) = post(address, &scoped, delete).await;
    assert_eq!(status, 200, "{deleted}");
    assert!(!elsewhere.exists());

    // 删除时省略目录，指向服务的工作目录。
    let (status, deleted) = post(
        address,
        "/api/v2/agent/delete",
        serde_json::json!({"agentType": "project-reviewer", "source": "projectSettings"}),
    )
    .await;
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(deleted["scope"], "project");
    assert!(!file.exists());
    assert_eq!(user_files(&server), ["deployer.md", "reviewer.md"]);
    server.serve.abort();
}
