//! 通过真实 TCP socket 测试 skill / command / slash-command 端点。
//!
//! `core-bootstrap` 里的路由级测试使用 `tower::oneshot`，跳过了 TCP、
//! HTTP 组帧和真实的 JSON 编解码。本套件以客户端的方式驱动真实的
//! `LocalService`，从而证明端点已接入生产组合根并能正确讲线协议。
//!
//! 原生用户资产在显式数据目录；同时隔离 HOME，避免读取真实的兼容资产。
//! 环境变量及当前目录是进程级状态，测试用同一把锁串行执行。

use core_bootstrap::LocalService;
use std::{future::pending, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LAUNCHER: &str = "skill-command-smoke-fixture";

/// 环境变量是进程级状态：四个测试必须依次启动服务，否则一个测试的
/// `USERPROFILE` 会被另一个测试在服务启动途中改掉。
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
        // 服务在 `drop` 之前已停止，不会读到被恢复后的值。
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

/// 最小 HTTP/1.1 客户端：每个连接只发一个请求，随后关闭。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&serde_json::Value>,
) -> (u16, serde_json::Value) {
    let body = body.map_or_else(String::new, |v| v.to_string());
    let mut socket = TcpStream::connect(address).await.unwrap();
    let authorization =
        token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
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
        serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid JSON `{body}`: {e}"))
    };
    (status, json)
}

/// 一个正在运行、目录完全隔离的服务。Rust 按字段声明顺序 drop，
/// 所以锁放在最后：先停止服务、释放临时目录并恢复环境，最后才放行下一个测试。
struct Running {
    address: SocketAddr,
    serve: tokio::task::JoinHandle<std::io::Result<()>>,
    /// 服务启动后装配好的工具运行时。`LocalService` 在开始监听时被消费，
    /// 所以要在那之前取出。查询工具需要一个由权限签发者创建的访问策略，
    /// 因此签发者和服务句柄都要保留；两者都由 `Arc` 组成，服务运行期间一直有效。
    tool_runtime: Option<(
        std::sync::Arc<tool_execution_contracts::ToolRuntimeService>,
        std::sync::Arc<tool_execution_contracts::ToolAuthority>,
    )>,
    /// 服务启动后装配好的上下文附件服务。可用资产的清单登记为它的一个
    /// 静态附件段，测试通过它确认清单确实进入了请求。
    attachments: Option<
        std::sync::Arc<context_management_contracts::context::service::ContextAttachmentsService>,
    >,
    /// 服务的可写数据目录（状态文件、数据库）。
    data: tempfile::TempDir,
    /// 项目级目录来自 `std::env::current_dir()`。服务从当前目录推导
    /// `<cwd>/.cac/commands`，所以启动期间把当前目录切到临时目录，drop 时恢复。
    _project: ProjectDir,
    /// 隔离兼容目录候选使用的 HOME。
    _home: IsolatedHome,
    /// 持有到测试结束，保证同一时刻只有一个测试在改环境变量。
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Running {
    /// 隔离的用户级技能目录（`<data>/skills`）。测试在这里写入夹具，
    /// 服务每次查询都会重新扫描，所以启动后写入也能被看到。
    fn user_skills_dir(&self) -> std::path::PathBuf {
        self.data.path().join("skills")
    }

    /// 隔离的用户级命令目录（`<data>/commands`）。
    fn user_commands_dir(&self) -> std::path::PathBuf {
        self.data.path().join("commands")
    }
}

/// 安装一个技能和一个命令作为夹具，返回技能文件的路径。
///
/// 两个目录每秒轮询一次，新资产要到下一轮才登记进斜杠注册表，而 Skill 工具
/// 和资产清单都以注册表记录的归属为准，所以写完之后等一轮。
async fn install_assets(server: &Running) -> std::path::PathBuf {
    let skill = server.user_skills_dir().join("deploy").join("SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: deploy\ndescription: Ship the workspace\n---\nRun the deploy.\n",
    )
    .unwrap();
    let command = server.user_commands_dir().join("release.md");
    std::fs::create_dir_all(command.parent().unwrap()).unwrap();
    std::fs::write(
        &command,
        "---\ndescription: Cut a release\n---\nShip a release.\n",
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    skill
}

/// 项目级目录来自 `std::env::current_dir()`。测试期间把它指向临时目录，
/// 这样 `<cwd>/.cac/commands` 也落在夹具里。
struct ProjectDir {
    previous: std::path::PathBuf,
    _directory: tempfile::TempDir,
}

impl ProjectDir {
    fn enter() -> Self {
        let previous = std::env::current_dir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        // 当前目录同样是进程级状态；调用方持有 `SERIAL`，期间没有别的测试运行。
        std::env::set_current_dir(directory.path()).unwrap();
        Self {
            previous,
            _directory: directory,
        }
    }

    fn path(&self) -> &std::path::Path {
        self._directory.path()
    }
}

impl Drop for ProjectDir {
    fn drop(&mut self) {
        // 同上。
        let _ = std::env::set_current_dir(&self.previous);
    }
}

/// 调用方先取 `SERIAL`，再把它传入：守卫随 `Running` 一起存活到测试结束，
/// 所以环境变量和当前目录在整个服务运行期间都只属于这一个测试。
async fn start(serial: tokio::sync::MutexGuard<'static, ()>) -> Running {
    start_with(serial, |_| {}).await
}

/// 启动服务，并在启动之前让 `setup` 向项目目录里放好文件，例如项目级的配置。
async fn start_with(
    serial: tokio::sync::MutexGuard<'static, ()>,
    setup: impl FnOnce(&std::path::Path),
) -> Running {
    start_with_user_settings(serial, None, setup).await
}

async fn start_with_user_settings(
    serial: tokio::sync::MutexGuard<'static, ()>,
    user_settings: Option<&str>,
    setup: impl FnOnce(&std::path::Path),
) -> Running {
    let home = IsolatedHome::new();
    if let Some(settings) = user_settings {
        let directory = home._directory.path().join(".cac");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("settings.json"), settings).unwrap();
    }
    let project = ProjectDir::enter();
    setup(project.path());
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let tool_runtime = service
        .tool_runtime()
        // The handle sits behind an `Arc`, so its fields are cloned rather
        // than moved out; both are `Arc`s themselves, so this is cheap.
        .map(|handle| (handle.service.clone(), handle.authority.clone()));
    let attachments = service.context_attachments();
    let serve = tokio::spawn(service.serve_until(pending()));
    // 等监听器开始接受连接后再发第一个请求。
    for _ in 0_u32..50 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Running {
        address,
        data,
        _home: home,
        _project: project,
        _serial: serial,
        serve,
        tool_runtime,
        attachments,
    }
}

fn asset_shape(v: &serde_json::Value, keys: &[&str]) {
    for k in keys {
        assert!(v.get(k).is_some(), "missing `{k}` in {v}");
    }
}

#[tokio::test]
async fn every_skill_command_and_slash_endpoint_is_reachable_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;

    // (方法, 路径, 带有效 token 时的预期状态码)
    let cases = [
        ("GET", "/api/v1/skill", 200),
        ("GET", "/api/v1/command", 200),
        ("GET", "/api/v1/commands", 200),
        ("GET", "/api/v1/slash-command", 200),
        ("GET", "/api/v1/skill/exists?id=does-not-exist", 200),
        ("GET", "/api/v1/skill/detail?id=does-not-exist", 404),
        ("GET", "/api/v1/command/does-not-exist", 404),
        ("DELETE", "/api/v1/command/does-not-exist", 404),
    ];
    for (method, path, want) in cases {
        let (status, body) = request(address, method, path, Some(LAUNCHER), None).await;
        assert_eq!(status, want, "{method} {path} -> {body}");
    }

    // 响应外层结构与 wire DTO 一致。
    let (_, skills) = request(address, "GET", "/api/v1/skill", Some(LAUNCHER), None).await;
    assert!(skills.is_array(), "{skills}");
    for s in skills.as_array().unwrap() {
        asset_shape(s, &["name", "description", "scope", "enabled", "location"]);
        assert!(
            s["scope"] == "user" || s["scope"] == "project",
            "scope must be user|project: {s}"
        );
    }
    let (_, commands) = request(address, "GET", "/api/v1/command", Some(LAUNCHER), None).await;
    assert!(commands.is_array());
    for c in commands.as_array().unwrap() {
        asset_shape(c, &["name", "description", "scope", "location"]);
    }
    let (_, slash) = request(
        address,
        "GET",
        "/api/v1/slash-command",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert!(slash.is_array());
    for c in slash.as_array().unwrap() {
        asset_shape(c, &["name", "description", "aliases"]);
    }
    // 每个发现的技能同时也是一条斜杠命令：这就是 `/<name>` 契约。
    let skill_names: Vec<&str> = skills
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["enabled"] == true)
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    let slash_names: Vec<&str> = slash
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    for name in &skill_names {
        assert!(
            slash_names.contains(name),
            "skill `{name}` must be registered as a slash command"
        );
    }

    server.serve.abort();
}

#[tokio::test]
async fn bundled_skills_are_listed_only_when_the_caller_asks_for_them() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let bundled = [
        "batch",
        "debug",
        "doctor",
        "keybindings-help",
        "loop",
        "schedule",
        "skillify",
        "slim-permission-prompts",
        "update-config",
    ];

    // 默认的清单不含内置技能。
    let (status, listed) = request(address, "GET", "/api/v1/skill", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{listed}");
    let default_names = names_of(&listed);

    let (status, listed) = request(
        address,
        "GET",
        "/api/v1/skill?includeBundled=true",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert!(listed.is_array(), "{listed}");
    let with_bundled = names_of(&listed);

    for name in bundled {
        assert!(
            with_bundled.iter().any(|listed| listed == name),
            "`{name}` is missing from {with_bundled:?}"
        );
        assert!(
            !default_names.iter().any(|listed| listed == name),
            "`{name}` is bundled and must not be in the default list {default_names:?}"
        );
    }
    // 内置清单是默认清单的超集：两个清单都带上了工作目录里的技能。
    assert!(default_names.iter().all(|name| with_bundled.contains(name)));
    assert!(with_bundled.len() > default_names.len());
    for skill in listed.as_array().unwrap() {
        asset_shape(
            skill,
            &[
                "name",
                "description",
                "scope",
                "enabled",
                "location",
                "skillState",
                "userInvocable",
            ],
        );
        assert_eq!(skill["skillState"], "on", "{skill}");
        assert_eq!(skill["enabled"], true, "{skill}");
    }
    let keybindings_help = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == "keybindings-help")
        .expect("listed");
    assert_eq!(keybindings_help["userInvocable"], false);

    // 内置技能可以像其他技能一样加载。
    let (status, detail) = request(
        address,
        "GET",
        "/api/v1/skill/detail?id=debug",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert!(detail.to_string().contains("Debug Skill"), "{detail}");

    server.serve.abort();
}

#[tokio::test]
async fn every_endpoint_rejects_a_missing_or_wrong_token_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let protected = [
        ("GET", "/api/v1/skill"),
        ("GET", "/api/v1/command"),
        ("GET", "/api/v1/slash-command"),
        ("POST", "/api/v1/slash-command/execute"),
        ("POST", "/api/v1/skill/validate"),
    ];
    for (method, path) in protected {
        let (status, _) = request(address, method, path, None, Some(&serde_json::json!({}))).await;
        assert_eq!(status, 401, "{method} {path} without token");
        let (status, _) = request(
            address,
            method,
            path,
            Some("not-the-token"),
            Some(&serde_json::json!({})),
        )
        .await;
        assert_eq!(status, 401, "{method} {path} with wrong token");
    }
    server.serve.abort();
}

#[tokio::test]
async fn slash_execute_round_trips_json_over_tcp() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;

    // 未知命令：错误外层结构是合法 JSON，并带有稳定的错误码。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/slash-command/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "line": "/definitely-not-registered" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["code"], "not_found");

    // 格式错误的输入是校验错误，而不是 500。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/slash-command/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "line": "no-leading-slash" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");

    // 对不可读的路径，validate 返回结构化的问题列表。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skill/validate",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "filePath": "Z:/definitely/missing/skill.md" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["valid"], false);
    assert!(body["errors"].is_array());

    server.serve.abort();
}

#[tokio::test]
async fn enable_and_disable_persist_through_the_real_data_directory() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;

    // 服务运行在隔离的空目录里，所以夹具由测试自己写入。必须是一个已知的
    // 技能，下面的每一步才真正执行到：之前目录为空时，这里只会对一个不存在
    // 的名称断言 404，禁用和落盘从未被验证过。
    let skills_dir = server.user_skills_dir();
    std::fs::create_dir_all(skills_dir.join("persist-me")).unwrap();
    std::fs::write(
        skills_dir.join("persist-me").join("SKILL.md"),
        "---\nname: persist-me\ndescription: used by the persistence test\n---\nBody.\n",
    )
    .unwrap();
    let (_, skills) = request(address, "GET", "/api/v1/skill", Some(LAUNCHER), None).await;
    let listed = skills
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "persist-me")
        .expect("the fixture skill is listed");
    assert_eq!(listed["enabled"], true, "a fresh skill starts enabled");

    // 禁用。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skill/disable",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "id": "persist-me" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true);

    // 状态文件位于服务自己的数据目录中，并且记下了这个技能。
    let state_path = server.data.path().join("extensions/skills.json");
    let state =
        std::fs::read_to_string(&state_path).expect("disabling a skill must write the state file");
    assert!(
        state.contains("persist-me"),
        "the disabled set must be persisted: {state}"
    );
    // 列表反映持久化后的状态。
    let (_, skills) = request(address, "GET", "/api/v1/skill", Some(LAUNCHER), None).await;
    let listed = skills
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "persist-me")
        .unwrap();
    assert_eq!(listed["enabled"], false);

    // 重新启用。
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/skill/enable",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "id": "persist-me" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let state = std::fs::read_to_string(&state_path).unwrap();
    assert!(
        !state.contains("persist-me"),
        "re-enabling must remove the skill from the disabled set: {state}"
    );
    server.serve.abort();
}

/// 启动真实的服务，确认 agent 调用技能或命令所依赖的两个入口已经接通：
/// `Skill` 工具注册在工具运行时里，模型能发现并调用它。
#[tokio::test]
async fn the_server_registers_the_skill_tool_at_startup() {
    // Listing the registered tools needs an access policy, which only the
    // authority that issued the registrations can mint.
    use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolSchemaQuery};
    let server = start(SERIAL.lock().await).await;
    let (runtime, authority) = server
        .tool_runtime
        .expect("the server assembles a tool runtime");
    let caller = authority
        .caller("skill-command-smoke".into(), "session".into(), Vec::new())
        .expect("the authority mints a caller");
    let access = ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default())
        .expect("the authority accepts the root scope");
    let listed = runtime
        .schemas(&ToolSchemaQuery::new(access))
        .expect("the registered tools can be listed");
    let names: Vec<String> = listed
        .infos()
        .iter()
        .map(|info| info.schema.name.as_str().to_owned())
        .collect();
    assert!(
        names.iter().any(|name| name == "Skill"),
        "the Skill tool must be registered at startup; registered tools: {names:?}"
    );
    server.serve.abort();
}

/// 启动真实的服务，确认可用资产的清单进入了每次请求：上下文注入把它
/// 登记为附件服务的一个静态附件段，模型据此发现可以调用哪些技能和命令。
// `static_attachments` 的入参仍然带有已弃用的 `collect_type` 字段，这里只能继续使用它。
#[allow(deprecated)]
#[tokio::test]
async fn the_server_puts_the_available_assets_into_every_request() {
    use context_management_contracts::context::context_attachments::{
        AttachmentContext, CollectType, attachment_subtype,
    };
    use core_contracts::SessionId;

    let server = start(SERIAL.lock().await).await;
    // Give the catalogue something to list. The catalogues rescan on every
    // query, so a skill written after startup is picked up without a restart.
    let skills = server.user_skills_dir();
    std::fs::create_dir_all(skills.join("deploy")).unwrap();
    std::fs::write(
        skills.join("deploy").join("SKILL.md"),
        "---\nname: deploy\ndescription: Ship the workspace\n---\nRun the deploy.\n",
    )
    .unwrap();
    // The skill catalogue registers a new asset with the slash registry on
    // its next poll, which runs once a second, and the listing is built from
    // the registry. Wait for that poll before reading the listing.
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let attachments = server
        .attachments
        .expect("the server assembles the context attachments service");
    let request = AttachmentContext {
        session_id: SessionId::from("skill-command-smoke"),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        // 与真实模型相当的上下文窗口：清单中描述的总预算是它的 1%。
        context_window: 200_000,
        model: core_contracts::ModelRef {
            provider_id: Some("test-provider".into()),
            model_id: "test-model".into(),
        },
    };
    let listing = attachments
        .api
        .static_attachments(&request)
        .expect("the static attachments are assembled")
        .into_iter()
        .filter(|attachment| attachment.subtype == attachment_subtype::SKILL_LISTING)
        .map(|attachment| {
            attachment
                .content
                .as_str()
                .map(str::to_owned)
                .expect("the skill listing carries text")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        listing.contains("`/deploy`: Ship the workspace"),
        "the listing must describe the installed skill; got: {listing:?}"
    );
    server.serve.abort();
}

/// 通过 SDK 调用技能、命令和斜杠命令的全部读写在真实的服务上走一遍。
#[tokio::test]
async fn every_skill_and_command_call_of_the_sdk_works() {
    let server = start(SERIAL.lock().await).await;
    let skill_file = install_assets(&server).await;
    use codeagent_sdk::{ClientOptions, SdkError, types::responses::skill::SkillInfo, v1};
    use serde_json::{Value, json};

    fn dto<T: serde::de::DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    let mut options =
        ClientOptions::new(format!("http://{}", server.address), "fixture", "fixture");
    options.auth_token = Some(LAUNCHER.to_owned());
    let client = v1::create_code_agent_client_data(options).await.unwrap();

    // Skills: list, exists, detail, disable, enable, validate.
    let skill = |skills: &[SkillInfo]| {
        skills
            .iter()
            .find(|skill| skill.name == "deploy")
            .cloned()
            .expect("the installed skill is listed")
    };
    let listed = client.skill_list(None).await.unwrap();
    let deploy = skill(&listed);
    assert_eq!(deploy.description.as_deref(), Some("Ship the workspace"));
    assert_eq!(deploy.enabled, Some(true));

    let exists = client
        .skill_exists(&dto(json!({"id":"deploy"})))
        .await
        .unwrap();
    assert!(exists.success && exists.data.is_exist, "{exists:?}");
    let missing = client
        .skill_exists(&dto(json!({"id":"not-installed"})))
        .await
        .unwrap();
    assert!(!missing.data.is_exist, "{missing:?}");

    let detail = client
        .skill_detail(&dto(json!({"id":"deploy"})))
        .await
        .unwrap();
    assert!(
        detail.content.trim().ends_with("Run the deploy."),
        "the detail carries the skill's body: {:?}",
        detail.content
    );
    assert!(!detail.truncated, "{detail:?}");

    client
        .skill_disable(&dto(json!({"id":"deploy"})))
        .await
        .unwrap();
    assert_eq!(
        skill(&client.skill_list(None).await.unwrap()).enabled,
        Some(false)
    );
    client
        .skill_enable(&dto(json!({"id":"deploy"})))
        .await
        .unwrap();
    assert_eq!(
        skill(&client.skill_list(None).await.unwrap()).enabled,
        Some(true)
    );

    let report = client
        .skill_validate(&dto(json!({"filePath":skill_file.to_string_lossy()})))
        .await
        .unwrap();
    assert!(
        report.valid,
        "the installed skill must validate: {report:?}"
    );

    // Commands: list, detail, list-all. These types come from the wire crate;
    // they are compared as JSON so the test does not depend on field types.
    let as_json = |value: &dyn erased::Json| value.as_json();
    mod erased {
        pub trait Json {
            fn as_json(&self) -> serde_json::Value;
        }
        impl<T: serde::Serialize> Json for T {
            fn as_json(&self) -> serde_json::Value {
                serde_json::to_value(self).unwrap()
            }
        }
    }
    let commands = client.command_list(None).await.unwrap();
    let release = commands
        .iter()
        .find(|command| as_json(command)["name"] == "release")
        .expect("the installed command is listed");
    assert_eq!(as_json(release)["description"], "Cut a release");
    let detail = client.command_detail("release").await.unwrap();
    assert_eq!(as_json(&detail)["name"], "release");
    let all = client.command_list_all().await.unwrap();
    assert!(
        all.commands
            .iter()
            .any(|command| as_json(command)["name"] == "release")
    );

    // Deleting through the SDK removes the asset from the disk and from the
    // catalogue; nothing is deleted for an asset that is not installed.
    let scratch_skill = server.user_skills_dir().join("scratch").join("SKILL.md");
    std::fs::create_dir_all(scratch_skill.parent().unwrap()).unwrap();
    std::fs::write(
        &scratch_skill,
        "---\nname: scratch\ndescription: To be deleted\n---\nBody.\n",
    )
    .unwrap();
    let scratch_command = server.user_commands_dir().join("scratch.md");
    std::fs::write(
        &scratch_command,
        "---\ndescription: To be deleted\n---\nBody.\n",
    )
    .unwrap();
    let removed = client
        .skill_remove(&dto(json!({"id":"scratch"})))
        .await
        .unwrap();
    assert_eq!(as_json(&removed)["success"], true, "{removed:?}");
    assert!(
        !scratch_skill.parent().unwrap().exists(),
        "the skill's directory is gone"
    );
    assert!(
        client
            .skill_list(None)
            .await
            .unwrap()
            .iter()
            .all(|skill| skill.name != "scratch")
    );
    let removed = client.command_remove("scratch").await.unwrap();
    assert_eq!(as_json(&removed)["success"], true, "{removed:?}");
    assert!(!scratch_command.exists(), "the command's file is gone");
    assert!(
        client
            .command_list(None)
            .await
            .unwrap()
            .iter()
            .all(|command| as_json(command)["name"] != "scratch")
    );
    assert!(
        client
            .skill_remove(&dto(json!({"id":"not-installed"})))
            .await
            .is_err()
    );
    assert!(client.command_remove("not-installed").await.is_err());

    // Slash commands: the registry lists both assets, and executing a command
    // through the SDK submits its body as a Turn.
    let slash = client.slash_command_list().await.unwrap();
    let registered: Vec<String> = slash
        .iter()
        .map(|info| info.name.trim_start_matches('/').to_owned())
        .collect();
    assert!(
        registered.iter().any(|name| name == "deploy"),
        "the skill is registered as a slash command: {registered:?}"
    );
    assert!(
        registered.iter().any(|name| name == "release"),
        "the command is registered as a slash command: {registered:?}"
    );

    // Executing a command submits the body to a session, so a session is
    // required: without one the call is a validation error, and a session that
    // does not exist is "not found". Nothing is accepted and silently dropped.
    fn status_of(
        result: &Result<
            codeagent_sdk::types::responses::slash_command::SlashCommandExecuteResponse,
            SdkError,
        >,
    ) -> u16 {
        match result {
            Ok(_) => 200,
            Err(
                SdkError::Api { status, .. }
                | SdkError::HttpResponse { status, .. }
                | SdkError::HttpStatus(status),
            ) => status.as_u16(),
            Err(error) => panic!("an unexpected SDK error: {error:?}"),
        }
    }
    let no_session = client
        .slash_command_execute(&dto(json!({"line":"/release"})))
        .await;
    assert_eq!(status_of(&no_session), 400, "{no_session:?}");
    // Since sessions are persisted lazily (2026-12-14, master), the conversation
    // runtime takes a submission for a session it has not seen as well. This
    // endpoint does not look sessions up itself: the body is handed over, and
    // the answer is the body and an id to follow the run with.
    let unknown_session = client
        .slash_command_execute(&dto(
            json!({"line":"/release","session_id":"skill-command-smoke-session"}),
        ))
        .await
        .expect("the body is submitted for a session the admission does not know");
    assert_eq!(unknown_session.field_type, "submit", "{unknown_session:?}");
    assert!(
        unknown_session
            .turn_id
            .as_ref()
            .and_then(|id| id.as_deref())
            .is_some_and(|id| !id.is_empty()),
        "{unknown_session:?}"
    );

    // The turn admission only knows the sessions it recorded itself. A session
    // a client created through the API belongs to the conversation runtime
    // instead, and the body is submitted there: the answer is the body and an
    // id to follow the run with, as for any other submission.
    let address = server.address;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let session_id = created["id"].as_str().expect("a session id");
    let executed = client
        .slash_command_execute(&dto(json!({"line":"/release","session_id":session_id})))
        .await
        .expect("the body is submitted to the session");
    assert_eq!(executed.field_type, "submit", "{executed:?}");
    assert!(
        executed
            .turn_id
            .as_ref()
            .and_then(|id| id.as_deref())
            .is_some_and(|id| !id.is_empty()),
        "{executed:?}"
    );
    assert!(!executed.content.trim().is_empty(), "{executed:?}");

    // An unknown command is refused before any session is looked at.
    let unknown = client
        .slash_command_execute(&dto(json!({"line":"/definitely-not-registered"})))
        .await;
    assert_eq!(status_of(&unknown), 404, "{unknown:?}");
    server.serve.abort();
}

/// 模型一侧看到的 `Skill` 工具：注册在服务的工具运行时里，是只读工具，
/// 只接受一个必填参数 `name`。
///
/// 执行一次工具调用要经过执行前的权限策略，而策略会读取这次调用所属会话的
/// 元数据，所以调用必须属于一个真实存在的会话。本套件启动的服务没有创建
/// 会话的接口（`Client::create_session` 返回 404），无法在这里执行调用；
/// 加载技能和命令正文的逻辑由 `skill-management` 自己的测试覆盖。
#[tokio::test]
async fn the_skill_tool_is_exposed_to_the_model() {
    use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolEffect, ToolSchemaQuery};

    let server = start(SERIAL.lock().await).await;
    let (runtime, authority) = server
        .tool_runtime
        .clone()
        .expect("the server assembles a tool runtime");
    let caller = authority
        .caller("skill-command-smoke".into(), "session".into(), Vec::new())
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default()).unwrap();
    let listed = runtime
        .schemas(&ToolSchemaQuery::new(access))
        .expect("the registered tools can be listed");
    let skill = listed
        .infos()
        .iter()
        .find(|info| info.schema.name.as_str() == "Skill")
        .expect("the Skill tool is registered");
    assert_eq!(skill.effect, ToolEffect::ReadOnly);
    assert_eq!(
        skill.schema.input_schema["required"],
        serde_json::json!(["name"]),
        "the model names the asset to load: {}",
        skill.schema.input_schema
    );
    assert!(
        skill.schema.input_schema["properties"]["name"].is_object(),
        "{}",
        skill.schema.input_schema
    );
    server.serve.abort();
}

/// TUI 内置的 SDK 是按 v2 接口规范生成的，它的技能面板和命令面板全部走
/// `/api/v2`。这里按 TUI 实际发送的请求逐个重放：同样的路径、查询参数和
/// 请求体，确认服务端在 v2 下给出与 v1 相同的结果，返回的字段也恰好是 TUI
/// 的类型所认识的那一些。
#[tokio::test]
async fn the_requests_the_tui_sends_work_on_the_v2_paths() {
    let server = start(SERIAL.lock().await).await;
    install_assets(&server).await;
    let address = server.address;
    // The TUI passes the directory it is connected to with every call.
    let directory = query_value(&server.user_skills_dir().to_string_lossy());

    // List: the TUI asks for bundled skills as well.
    let (status, skills) = request(
        address,
        "GET",
        &format!("/api/v2/skill?directory={directory}&includeBundled=true"),
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{skills}");
    let deploy = skills
        .as_array()
        .expect("a list")
        .iter()
        .find(|skill| skill["name"] == "deploy")
        .expect("the installed skill is listed");
    // Exactly the fields the TUI's type knows; it refuses unknown ones.
    let known = [
        "name",
        "description",
        "location",
        "content",
        "userInvocable",
        "source",
        "scope",
        "enabled",
        "skillState",
        "pluginName",
    ];
    for key in deploy.as_object().expect("an object").keys() {
        assert!(known.contains(&key.as_str()), "unknown field {key}");
    }
    for required in ["name", "location", "content"] {
        assert!(
            deploy.get(required).is_some(),
            "{required} is required by the TUI"
        );
    }
    assert_eq!(deploy["scope"], "user");
    assert_eq!(deploy["enabled"], true);
    assert_eq!(deploy["skillState"], "on");

    // Exists: the TUI names the scope it is asking about.
    let exists = |project: bool| {
        format!("/api/v2/skill/exists?id=deploy&directory={directory}&isProject={project}")
    };
    let (status, body) = request(address, "GET", &exists(false), Some(LAUNCHER), None).await;
    assert_eq!(
        (status, body["data"]["isExist"].clone()),
        (200, serde_json::json!(true)),
        "{body}"
    );
    let (_, body) = request(address, "GET", &exists(true), Some(LAUNCHER), None).await;
    assert_eq!(
        body["data"]["isExist"], false,
        "the skill is a user-level one: {body}"
    );

    // Disable and enable. Both carry the same request body.
    let toggle = serde_json::json!({ "id": "deploy", "directory": directory });
    let (status, receipt) = request(
        address,
        "POST",
        "/api/v2/skill/disable",
        Some(LAUNCHER),
        Some(&toggle),
    )
    .await;
    assert_eq!(
        (status, receipt["success"].clone()),
        (200, serde_json::json!(true)),
        "{receipt}"
    );
    assert!(receipt["message"].is_string(), "{receipt}");
    let (status, receipt) = request(
        address,
        "POST",
        "/api/v2/skill/enable",
        Some(LAUNCHER),
        Some(&toggle),
    )
    .await;
    assert_eq!(
        (status, receipt["success"].clone()),
        (200, serde_json::json!(true)),
        "{receipt}"
    );

    // A skill for the removal below to take away, written the way a user adds
    // one: `skill.add` installs a skill from the marketplace, which is not
    // delivered yet, so the server offers no way to add a skill.
    let file = server.user_skills_dir().join("fresh").join("SKILL.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "---\nname: fresh\ndescription: To be removed\n---\nBody.\n",
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // Remove.
    let removal = serde_json::json!({ "id": "fresh", "scope": "user", "directory": directory });
    let (status, body) = request(
        address,
        "DELETE",
        "/api/v2/skill",
        Some(LAUNCHER),
        Some(&removal),
    )
    .await;
    assert_eq!(
        (status, body["success"].clone()),
        (200, serde_json::json!(true)),
        "{body}"
    );
    assert!(!file.exists());

    // Commands.
    let (status, commands) = request(
        address,
        "GET",
        &format!("/api/v2/command?directory={directory}"),
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{commands}");
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["name"] == "release"),
        "{commands}"
    );
    server.serve.abort();
}

/// Encode a value for a query string: letters, digits and `-_.~` stay as they
/// are, everything else becomes `%XX`.
fn query_value(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// 客户端（例如 TUI）把用户输入的 `/名称 参数` 拆成命令名和参数，发到会话命令
/// 接口。服务端载入对应的技能或命令，把正文作为输入提交给该会话，并返回
/// 受理回执；模型因此不需要通过工具来加载技能。
#[tokio::test]
async fn a_session_command_loads_the_asset_and_submits_it_to_the_session() {
    let server = start(SERIAL.lock().await).await;
    install_assets(&server).await;
    let address = server.address;

    let (status, session) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().expect("a session id");
    let command = format!("/api/v2/session/{session_id}/command");

    // A skill, with the fields the TUI sends. A field without a value is left
    // out rather than sent as null, which is also how the TUI's SDK does it.
    let (status, receipt) = request(
        address,
        "POST",
        &command,
        Some(LAUNCHER),
        Some(&serde_json::json!({
            "messageID": "message-1",
            "command": "deploy",
            "arguments": "",
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    assert_eq!(receipt["status"], "started", "{receipt}");
    assert_eq!(receipt["session_id"], session_id, "{receipt}");
    assert_eq!(receipt["message_id"], "message-1", "{receipt}");
    assert!(
        receipt["prompt_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "{receipt}"
    );

    // A command, with arguments.
    let (status, receipt) = request(
        address,
        "POST",
        &command,
        Some(LAUNCHER),
        Some(&serde_json::json!({ "command": "release", "arguments": "hello world" })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");

    // An unregistered name is not found, and a request without a command is
    // refused; neither reaches the session.
    let (status, body) = request(
        address,
        "POST",
        &command,
        Some(LAUNCHER),
        Some(&serde_json::json!({ "command": "not-registered" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let (status, body) = request(
        address,
        "POST",
        &command,
        Some(LAUNCHER),
        Some(&serde_json::json!({ "arguments": "x" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");

    // The route needs a token like every write.
    let (status, _) = request(
        address,
        "POST",
        &command,
        None,
        Some(&serde_json::json!({ "command": "deploy" })),
    )
    .await;
    assert_eq!(status, 401);
    server.serve.abort();
}

/// v2 契约为技能、命令和斜杠命令声明的其余操作。TUI 的 SDK 由 v2 契约生成，
/// 所以这些路径必须提供与 v1 相同的结果。
#[tokio::test]
async fn the_remaining_v2_paths_of_skills_commands_and_slash_commands_work() {
    let server = start(SERIAL.lock().await).await;
    install_assets(&server).await;
    let address = server.address;

    // Skill detail: the name is in the path, the answer carries the body.
    let (status, skill) =
        request(address, "GET", "/api/v2/skill/deploy", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{skill}");
    assert_eq!(skill["success"], true, "{skill}");
    assert_eq!(skill["data"]["id"], "deploy", "{skill}");
    assert_eq!(skill["data"]["content"], "Run the deploy.", "{skill}");
    assert_eq!(skill["data"]["scope"], "user", "{skill}");
    let (status, body) = request(
        address,
        "GET",
        "/api/v2/skill/not-installed",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");

    // Every command: the answer is the array itself.
    let (status, commands) =
        request(address, "GET", "/api/v2/command/all", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{commands}");
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["name"] == "release"),
        "{commands}"
    );

    // Command detail: metadata only; a missing command answers `null`.
    let (status, detail) = request(
        address,
        "GET",
        "/api/v2/command/release/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["commandId"], "release", "{detail}");
    assert_eq!(detail["description"], "Cut a release", "{detail}");
    let (status, missing) = request(
        address,
        "GET",
        "/api/v2/command/not-registered/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(
        (status, missing.clone()),
        (200, serde_json::Value::Null),
        "{missing}"
    );

    // Command removal answers with the file it took away.
    let scratch = server.user_commands_dir().join("scratch-v2.md");
    std::fs::write(&scratch, "---\ndescription: scratch\n---\nBody.\n").unwrap();
    let (status, removed) = request(
        address,
        "DELETE",
        "/api/v2/command/scratch-v2",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{removed}");
    assert!(
        removed["path"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with("scratch-v2.md"),
        "{removed}"
    );
    assert!(!scratch.exists());
    let (status, body) = request(
        address,
        "DELETE",
        "/api/v2/command/scratch-v2",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");

    // The slash commands answer under v2 exactly as they do under v1.
    let (status, listed) = request(
        address,
        "GET",
        "/api/v2/slash-command",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["name"] == "release"),
        "{listed}"
    );
    let (status, session) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let (status, executed) = request(
        address,
        "POST",
        "/api/v2/slash-command/execute",
        Some(LAUNCHER),
        Some(&serde_json::json!({
            "line": "/release",
            "session_id": session["id"],
        })),
    )
    .await;
    assert_eq!(status, 200, "{executed}");
    assert_eq!(executed["type"], "submit", "{executed}");
    assert_eq!(executed["content"], "Ship a release.", "{executed}");
    server.serve.abort();
}

/// 当前注入给模型的技能清单文本。
// `static_attachments` 的入参仍然带有已弃用的 `collect_type` 字段，这里只能继续使用它。
#[allow(deprecated)]
fn listing_text(server: &Running) -> String {
    use context_management_contracts::context::context_attachments::{
        AttachmentContext, CollectType, attachment_subtype,
    };
    let attachments = server
        .attachments
        .as_ref()
        .expect("the server assembles the context attachments service");
    let request = AttachmentContext {
        session_id: core_contracts::SessionId::from("skill-command-smoke"),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 200_000,
        model: core_contracts::ModelRef {
            provider_id: Some("test-provider".into()),
            model_id: "test-model".into(),
        },
    };
    attachments
        .api
        .static_attachments(&request)
        .expect("the static attachments are assembled")
        .into_iter()
        .filter(|attachment| attachment.subtype == attachment_subtype::SKILL_LISTING)
        .map(|attachment| {
            attachment
                .content
                .as_str()
                .map(str::to_owned)
                .expect("the skill listing carries text")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn names_of(items: &serde_json::Value) -> Vec<String> {
    items
        .as_array()
        .expect("an array")
        .iter()
        .filter_map(|item| item["name"].as_str().map(str::to_owned))
        .collect()
}

async fn set_skill_state(
    address: std::net::SocketAddr,
    id: &str,
    state: Option<&str>,
) -> serde_json::Value {
    let body = match state {
        Some(state) => serde_json::json!({ "id": id, "state": state }),
        None => serde_json::json!({ "id": id }),
    };
    let (status, answer) = request(
        address,
        "POST",
        "/api/v2/skill/enable",
        Some(LAUNCHER),
        Some(&body),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    answer
}

async fn skill_state_of(address: std::net::SocketAddr, id: &str) -> serde_json::Value {
    let (status, skills) = request(address, "GET", "/api/v2/skill", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{skills}");
    skills
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("{id} is listed: {skills}"))
}

/// 四种可见性状态通过接口设置，并决定技能出现在哪里、谁能调用它。
#[tokio::test]
async fn the_four_visibility_states_are_served_and_enforced() {
    let server = start(SERIAL.lock().await).await;
    install_assets(&server).await;
    let address = server.address;
    let (status, session) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap().to_owned();

    // `name-only`: listed for the model with its name alone, callable by the user.
    let answer = set_skill_state(address, "deploy", Some("name-only")).await;
    assert_eq!(answer["success"], true, "{answer}");
    assert_eq!(answer["message"], "skill deploy set to name-only");
    let skill = skill_state_of(address, "deploy").await;
    assert_eq!(skill["skillState"], "name-only", "{skill}");
    assert_eq!(skill["enabled"], true, "{skill}");
    let listing = listing_text(&server);
    assert!(listing.contains("- `/deploy`\n"), "{listing}");
    assert!(
        !listing.contains("`/deploy`: Ship the workspace"),
        "{listing}"
    );
    let (status, answer) = command_status(
        address,
        &session_id,
        serde_json::json!({ "command": "deploy" }),
    )
    .await;
    assert_eq!(
        status, 202,
        "a name-only skill can still be called by the user: {answer}"
    );

    // `user-only`: hidden from the model, refused when the model's tool loads it.
    set_skill_state(address, "deploy", Some("user-only")).await;
    assert!(!listing_text(&server).contains("`/deploy`"));
    let (status, answer) = command_status(
        address,
        &session_id,
        serde_json::json!({ "command": "deploy" }),
    )
    .await;
    assert_eq!(
        status, 202,
        "a user-only skill can be called by the user: {answer}"
    );

    // `off`: refused for everyone.
    let (status, answer) = request(
        address,
        "POST",
        "/api/v2/skill/disable",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "id": "deploy" })),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    let skill = skill_state_of(address, "deploy").await;
    assert_eq!(skill["skillState"], "off", "{skill}");
    assert_eq!(skill["enabled"], false, "{skill}");
    let (status, answer) = command_status(
        address,
        &session_id,
        serde_json::json!({ "command": "deploy" }),
    )
    .await;
    assert_eq!(status, 403, "{answer}");
    // The category is `forbidden`; the specific reason is kept in `error_code`.
    assert_eq!(answer["error"]["code"], "forbidden", "{answer}");
    assert_eq!(
        answer["error"]["error_code"], "command_not_invocable",
        "{answer}"
    );

    // Without `state` the skill is fully enabled again.
    set_skill_state(address, "deploy", None).await;
    assert_eq!(skill_state_of(address, "deploy").await["skillState"], "on");
    assert!(listing_text(&server).contains("`/deploy`: Ship the workspace"));
    server.serve.abort();
}

/// 发送会话命令，返回状态码和返回内容。
async fn command_status(
    address: std::net::SocketAddr,
    session_id: &str,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    request(
        address,
        "POST",
        &format!("/api/v2/session/{session_id}/command"),
        Some(LAUNCHER),
        Some(&body),
    )
    .await
}

/// v2 会话命令在缺少 `command` 时稳定拒绝：请求里没有命令或只有 `parts` 都
/// 返回 400，`parts` 不能代替 `command`，也不产生受理回执。
#[tokio::test]
async fn the_session_command_requires_a_command() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let session_id = created["id"].as_str().expect("a session id");

    let bodies = [
        serde_json::json!({}),
        serde_json::json!({
            "parts": [{"type": "file", "mime": "text/plain", "url": "data:text/plain;base64,aGk="}]
        }),
    ];
    for body in bodies {
        let (status, answer) = request(
            address,
            "POST",
            &format!("/api/v2/session/{session_id}/command"),
            Some(LAUNCHER),
            Some(&body),
        )
        .await;
        assert_eq!(status, 400, "{body}: {answer}");
        let answer = answer.to_string();
        assert!(answer.contains("command is required"), "{body}: {answer}");
        assert!(!answer.contains("commandUuid"), "{body}: {answer}");
    }
    server.serve.abort();
}

/// 文件头中的调用控制字段决定用户和模型各自能否调用。
#[tokio::test]
async fn the_calling_switches_in_the_frontmatter_are_enforced() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    std::fs::create_dir_all(server.user_skills_dir().join("hidden")).unwrap();
    std::fs::write(
        server.user_skills_dir().join("hidden").join("SKILL.md"),
        "---\nname: hidden\ndescription: Only for the model\nuser-invocable: false\n---\nBody.\n",
    )
    .unwrap();
    std::fs::create_dir_all(server.user_commands_dir()).unwrap();
    std::fs::write(
        server.user_commands_dir().join("secret.md"),
        "---\ndescription: Not offered to anyone\nhide-from-slash-command-tool: true\n---\nBody.\n",
    )
    .unwrap();
    // The slash registry is synchronised once a second.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (status, session) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap().to_owned();

    let (_, listed) = request(
        address,
        "GET",
        "/api/v1/slash-command",
        Some(LAUNCHER),
        None,
    )
    .await;
    let names = names_of(&listed);
    assert!(!names.contains(&"hidden".to_owned()), "{names:?}");
    assert!(!names.contains(&"secret".to_owned()), "{names:?}");

    // The skill is still reported by the catalogue, with its switch.
    let (_, skills) = request(address, "GET", "/api/v2/skill", Some(LAUNCHER), None).await;
    let hidden = skills
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == "hidden")
        .expect("the skill is listed");
    assert_eq!(hidden["userInvocable"], false, "{hidden}");

    // Calling it as a slash command is refused.
    let (status, answer) = command_status(
        address,
        &session_id,
        serde_json::json!({ "command": "hidden" }),
    )
    .await;
    assert_eq!(status, 403, "{answer}");
    let (status, answer) = command_status(
        address,
        &session_id,
        serde_json::json!({ "command": "secret" }),
    )
    .await;
    assert_eq!(status, 403, "{answer}");
    server.serve.abort();
}

/// 请求中的 `directory` 决定去哪里找项目级的技能和命令。
#[tokio::test]
async fn the_directory_of_the_request_selects_the_project_assets() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(first.path().join(".git")).unwrap();
    write_project_skill(first.path(), "only-first", "First.");
    write_project_skill(second.path(), "only-second", "Second.");
    write_project_command(
        &first.path().join(".cac").join("commands"),
        "in-first",
        "First command.",
    );
    write_project_command(
        &second.path().join(".cac").join("commands"),
        "in-second",
        "Second command.",
    );
    // A command in a directory below the repository root is found from there.
    write_project_command(
        &first
            .path()
            .join("packages")
            .join("one")
            .join(".cac")
            .join("commands"),
        "nested",
        "Nested command.",
    );
    // A command local to the working directory is not shared through the repository.
    write_project_command(
        &first.path().join(".cac").join("local").join("commands"),
        "mine",
        "Local command.",
    );

    async fn list(address: std::net::SocketAddr, path: String, query: String) -> serde_json::Value {
        let (status, items) = request(
            address,
            "GET",
            &format!("{path}?directory={query}"),
            Some(LAUNCHER),
            None,
        )
        .await;
        assert_eq!(status, 200, "{items}");
        items
    }
    let first_dir = first.path().to_string_lossy().replace('\\', "/");
    let second_dir = second.path().to_string_lossy().replace('\\', "/");
    let nested_dir = first
        .path()
        .join("packages")
        .join("one")
        .to_string_lossy()
        .replace('\\', "/");

    let list = |path: &str, directory: &str| list(address, path.to_owned(), directory.to_owned());
    let skills = list("/api/v2/skill", &first_dir).await;
    assert!(
        names_of(&skills).contains(&"only-first".to_owned()),
        "{skills}"
    );
    assert!(
        !names_of(&skills).contains(&"only-second".to_owned()),
        "{skills}"
    );
    let skills = list("/api/v2/skill", &second_dir).await;
    assert!(
        names_of(&skills).contains(&"only-second".to_owned()),
        "{skills}"
    );

    let commands = list("/api/v2/command/all", &nested_dir).await;
    let names = names_of(&commands);
    assert!(names.contains(&"nested".to_owned()), "{names:?}");
    assert!(
        names.contains(&"in-first".to_owned()),
        "commands of the repository root are found from a subdirectory: {names:?}"
    );
    assert!(!names.contains(&"in-second".to_owned()), "{names:?}");
    assert!(
        !names.contains(&"mine".to_owned()),
        "a local command belongs to its own directory: {names:?}"
    );
    let mine = list("/api/v2/command/all", &first_dir).await;
    assert!(names_of(&mine).contains(&"mine".to_owned()), "{mine}");
    let mine = mine
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == "mine")
        .unwrap();
    assert_eq!(mine["scope"], "global", "{mine}");
    server.serve.abort();
}

fn write_project_skill(root: &std::path::Path, name: &str, body: &str) {
    let file = root.join(".cac").join("skills").join(name).join("SKILL.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        file,
        format!("---\nname: {name}\ndescription: A project skill\n---\n{body}\n"),
    )
    .unwrap();
}

fn write_project_command(root: &std::path::Path, name: &str, body: &str) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join(format!("{name}.md")),
        format!("---\ndescription: A project command\n---\n{body}\n"),
    )
    .unwrap();
}

/// 命令的接口返回文件头中的策略字段，并推导自动补全用的参数提示。
#[tokio::test]
async fn commands_carry_their_policy_fields_and_argument_hints() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let commands = server.user_commands_dir();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(
        commands.join("review.md"),
        "---\ndescription: Review a change\nname: Code review\nargument-hint: \"[branch]\"\n\
         arguments: branch severity\nmodel: default\neffort: high\ncontext: fork\nagent: reviewer\n\
         allowed-tools: Read, Grep\nversion: \"1.2.0\"\n---\nReview $branch.\n",
    )
    .unwrap();
    std::fs::write(
        commands.join("fix.md"),
        "---\ndescription: Fix an issue\n---\nFix $1 then $ARGUMENTS.\n",
    )
    .unwrap();
    let (status, listed) = request(address, "GET", "/api/v2/command", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{listed}");
    let by = |name: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|command| command["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} is listed: {listed}"))
    };
    let review = by("review");
    assert_eq!(review["model"], "default", "{review}");
    assert_eq!(review["agent"], "reviewer", "{review}");
    assert_eq!(review["subtask"], true, "{review}");
    assert_eq!(review["version"], "1.2.0", "{review}");
    assert_eq!(review["hints"], serde_json::json!(["[branch]"]), "{review}");
    assert_eq!(review["scope"], "global", "{review}");
    assert_eq!(review["source"], "command", "{review}");
    assert_eq!(review["type"], "prompt", "{review}");
    let fix = by("fix");
    assert_eq!(
        fix["hints"],
        serde_json::json!(["$1", "$ARGUMENTS"]),
        "{fix}"
    );
    assert_eq!(fix["subtask"], false, "{fix}");

    // The detail carries the version too.
    let (status, detail) = request(
        address,
        "GET",
        "/api/v2/command/review/detail",
        Some(LAUNCHER),
        None,
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["version"], "1.2.0", "{detail}");
    server.serve.abort();
}

/// 用户在 `/名称` 之后输入的参数，按设计的几种写法替换进正文。
#[tokio::test]
async fn the_body_is_rendered_with_the_arguments_and_the_built_in_variables() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let commands = server.user_commands_dir();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(
        commands.join("fix.md"),
        "---\ndescription: Fix an issue\narguments: issue priority\n---\n\
         Fix $issue with $priority. Again: $0 and $1. All: $*. Directory: ${CODEAGENT3_SKILL_DIR}. \
         Session: ${CODEAGENT3_SESSION_ID}. Unknown: ${NOT_A_VARIABLE}. Broken: $ARGUMENTS[x].\n",
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (status, session) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap().to_owned();
    for path in [
        "/api/v1/slash-command/execute",
        "/api/v2/slash-command/execute",
    ] {
        let (status, executed) = request(
            address,
            "POST",
            path,
            Some(LAUNCHER),
            Some(&serde_json::json!({ "line": "/fix 42 high", "session_id": session_id })),
        )
        .await;
        assert_eq!(status, 200, "{executed}");
        let content = executed["content"].as_str().unwrap();
        assert!(content.contains("Fix 42 with high."), "{content}");
        assert!(content.contains("Again: 42 and high."), "{content}");
        assert!(content.contains("All: 42 high."), "{content}");
        // The directory of the command uses forward slashes.
        let directory = commands.to_string_lossy().replace('\\', "/");
        assert!(
            content.contains(&format!("Directory: {directory}.")),
            "{content}"
        );
        assert!(
            content.contains(&format!("Session: {session_id}.")),
            "{content}"
        );
        // Unknown variables and malformed placeholders stay as written.
        assert!(content.contains("Unknown: ${NOT_A_VARIABLE}."), "{content}");
        assert!(content.contains("Broken: $ARGUMENTS[x]."), "{content}");
    }
    // The session command used by the TUI goes through the same rendering.
    let (status, accepted) = request(
        address,
        "POST",
        &format!("/api/v2/session/{session_id}/command"),
        Some(LAUNCHER),
        Some(&serde_json::json!({ "command": "fix", "arguments": "7 low" })),
    )
    .await;
    assert_eq!(status, 202, "{accepted}");
    server.serve.abort();
}

/// 校验接口返回每个问题的字段、行号、说明和建议。
#[tokio::test]
async fn validation_reports_the_field_the_line_and_a_suggestion() {
    let server = start(SERIAL.lock().await).await;
    let address = server.address;
    let skill = server.user_skills_dir().join("broken").join("SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: broken\ndescription: A broken skill\ncontext: sideways\nshell: zsh\n---\nBody.\n",
    )
    .unwrap();
    let (status, report) = request(
        address,
        "POST",
        "/api/v2/skill/validate",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "filePath": skill.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["valid"], false, "{report}");
    let errors = report["errors"].as_array().unwrap();
    let by = |field: &str| {
        errors
            .iter()
            .find(|error| error["field"] == field)
            .cloned()
            .unwrap_or_else(|| panic!("{field} is reported: {errors:?}"))
    };
    // The file starts with `---` on line 1, so `context` is on line 4.
    let context = by("context");
    assert_eq!(context["line"].as_f64(), Some(4.0_f64), "{context}");
    assert_eq!(
        context["message"], "unknown context \"sideways\"",
        "{context}"
    );
    assert_eq!(context["suggestion"], "use `fork` or `inline`", "{context}");
    let shell = by("shell");
    assert_eq!(shell["line"].as_f64(), Some(5.0_f64), "{shell}");
    assert!(shell["suggestion"].is_string(), "{shell}");

    // A sound file passes.
    std::fs::write(&skill, "---\nname: broken\ndescription: Fine\n---\nBody.\n").unwrap();
    let (_, report) = request(
        address,
        "POST",
        "/api/v2/skill/validate",
        Some(LAUNCHER),
        Some(&serde_json::json!({ "filePath": skill.to_string_lossy() })),
    )
    .await;
    assert_eq!(report["valid"], true, "{report}");
    server.serve.abort();
}

/// 技能搜索默认开启：`skill_search` 工具已注册；清单列出常驻的扩展，并在末尾
/// 告诉模型怎样找到其余的；用户调用命令后会留下使用记录。
#[tokio::test]
async fn skill_search_is_registered_by_default_and_the_listing_points_to_it() {
    use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolEffect, ToolSchemaQuery};
    let server = start(SERIAL.lock().await).await;
    install_assets(&server).await;
    let (runtime, authority) = server
        .tool_runtime
        .as_ref()
        .expect("the server assembles a tool runtime");
    let caller = authority
        .caller("skill-command-smoke".into(), "session".into(), Vec::new())
        .expect("the authority mints a caller");
    let access = ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default())
        .expect("the authority accepts the root scope");
    let listed = runtime
        .schemas(&ToolSchemaQuery::new(access))
        .expect("the registered tools can be listed");
    let names: Vec<String> = listed
        .infos()
        .iter()
        .map(|info| info.schema.name.as_str().to_owned())
        .collect();
    for expected in ["Skill", "skill_search"] {
        assert!(
            names.iter().any(|name| name == expected),
            "{expected} must be registered at startup; registered tools: {names:?}"
        );
    }

    // The search tool is read-only and asks for the task keywords.
    let search = listed
        .infos()
        .iter()
        .find(|info| info.schema.name.as_str() == "skill_search")
        .expect("the search tool is registered");
    assert_eq!(search.effect, ToolEffect::ReadOnly);
    assert_eq!(
        search.schema.input_schema["required"],
        serde_json::json!(["query"]),
        "{}",
        search.schema.input_schema
    );

    // With few extensions all of them stay in the context, and the listing
    // tells the model how to find any other one.
    let listing = listing_text(&server);
    assert!(
        listing.contains("`/deploy`: Ship the workspace"),
        "{listing}"
    );
    assert!(listing.contains("`/release`: Cut a release"), "{listing}");
    assert!(
        listing.contains("skill_search"),
        "the listing must point the model at the search tool: {listing}"
    );

    // Using a command through the session endpoint leaves a usage record in
    // the global state file in the home directory.
    let (status, session) = request(
        server.address,
        "POST",
        "/api/v1/session",
        Some(LAUNCHER),
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap().to_owned();
    let send = || async {
        let (status, accepted) = request(
            server.address,
            "POST",
            &format!("/api/v2/session/{session_id}/command"),
            Some(LAUNCHER),
            Some(&serde_json::json!({ "command": "release" })),
        )
        .await;
        assert_eq!(status, 202, "{accepted}");
    };
    send().await;
    let home = std::env::var_os("USERPROFILE").expect("the test runs with an isolated home");
    let state_file = std::path::Path::new(&home).join(".cac.json");
    // The record is saved through the settings plugin by a background task, so it
    // appears a moment after the request was accepted.
    async fn release_record(state_file: &std::path::Path) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(state_file)
                && let Ok(state) = serde_json::from_str::<serde_json::Value>(&text)
                && let Some(record) = state["skillUsage"]["release"].as_object()
            {
                return serde_json::Value::Object(record.clone());
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "using a command writes a usage record"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
    // Only the number of uses and the time of the last one are stored, under
    // the name of the command.
    let first = release_record(&state_file).await;
    assert_eq!(first["usageCount"], 1_i32, "{first}");
    assert!(first["lastUseAt"].is_u64(), "{first}");
    assert_eq!(first.as_object().unwrap().len(), 2, "{first}");

    // Using it again at once does not count: repeated uses within a minute are
    // one use.
    send().await;
    assert_eq!(release_record(&state_file).await["usageCount"], 1_i32);
    server.serve.abort();
}

/// 技能搜索的开关是配置项 `skillSearchEnabled`，默认开启。把它写进项目级的
/// 配置文件并设为 `false` 后：`skill_search` 工具不再注册，全部扩展注入上下文，
/// 清单里也不再提示模型去搜索。
#[tokio::test]
async fn the_search_switch_is_read_from_the_settings_file() {
    use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolSchemaQuery};
    let server = start_with(SERIAL.lock().await, |project| {
        let settings = project.join(".cac").join("settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, "{\"skillSearchEnabled\": false}").unwrap();
    })
    .await;
    install_assets(&server).await;
    let (runtime, authority) = server
        .tool_runtime
        .as_ref()
        .expect("the server assembles a tool runtime");
    let caller = authority
        .caller("skill-command-smoke".into(), "session".into(), Vec::new())
        .expect("the authority mints a caller");
    let access = ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default())
        .expect("the authority accepts the root scope");
    let listed = runtime
        .schemas(&ToolSchemaQuery::new(access))
        .expect("the registered tools can be listed");
    let names: Vec<String> = listed
        .infos()
        .iter()
        .map(|info| info.schema.name.as_str().to_owned())
        .collect();
    assert!(names.iter().any(|name| name == "Skill"), "{names:?}");
    assert!(
        !names.iter().any(|name| name == "skill_search"),
        "the search tool is not registered while the switch is off: {names:?}"
    );

    // Every extension is injected, and the listing no longer points at the
    // search tool.
    let listing = listing_text(&server);
    assert!(
        listing.contains("`/deploy`: Ship the workspace"),
        "{listing}"
    );
    assert!(listing.contains("`/release`: Cut a release"), "{listing}");
    assert!(!listing.contains("skill_search"), "{listing}");
    server.serve.abort();
}

/// One hosted workspace observes all four asset catalogs with the same user flags.
/// A `.claude/.mcp.json` is not a source; Claude-format native MCP lives at the Git root.
#[tokio::test]
async fn sdv_enabled_compat_catalogs_share_one_host_and_preserve_native_mcp_priority() {
    let server = start_with_user_settings(
        SERIAL.lock().await,
        Some(r#"{"opencodeCompat":true,"claudeCompat":true,"agentsCompat":true}"#),
        |directory| {
            let write = |path: std::path::PathBuf, text: &str| {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            };
            std::fs::create_dir_all(directory.join(".git")).unwrap();
            for (root, tag, skill_dir, command_dir, agent_dir) in [
                (".opencode", "oc", "skill", "command", "agent"),
                (".claude", "claude", "skills", "commands", "agents"),
                (".agents", "agents", "skills", "commands", "agents"),
            ] {
                let root = directory.join(root);
                let skill = format!("{tag}-skill");
                write(
                    root.join(skill_dir).join(&skill).join("SKILL.md"),
                    &format!("---\nname: {skill}\ndescription: Compat skill\n---\nRun the skill.\n"),
                );
                write(
                    root.join(command_dir).join(format!("{tag}-command.md")),
                    "---\ndescription: Compat command\n---\nRun the command.\n",
                );
                write(
                    root.join(agent_dir).join(format!("{tag}-agent.md")),
                    &format!("---\nname: {tag}-agent\ndescription: Compat agent\n---\nRun the agent.\n"),
                );
            }
            // No network I/O: this test exercises transport classification and source precedence.
            write(
                directory.join(".mcp.json"),
                r#"{"mcpServers":{"shared-mcp":{"type":"ws","url":"wss://native.invalid/mcp"}}}"#,
            );
            write(
                directory.join(".claude/.mcp.json"),
                r#"{"mcpServers":{"not-a-source":{"type":"ws","url":"wss://ignored.invalid/mcp"}}}"#,
            );
            write(
                directory.join("opencode.jsonc"),
                r#"{/* compat */ "mcp":{
                    "shared-mcp":{"type":"remote","url":"https://shadowed.invalid/sse"},
                    "oc-mcp":{"type":"remote","url":"https://source.invalid/sse"}
                }}"#,
            );
        },
    )
    .await;
    let address = server.address;
    for (path, kind) in [
        ("/api/v2/skill", "skill"),
        ("/api/v2/command/all", "command"),
        ("/api/v2/agent", "agent"),
    ] {
        let (status, items) = request(address, "GET", path, Some(LAUNCHER), None).await;
        assert_eq!(status, 200, "{path}: {items}");
        let names = names_of(&items);
        for tag in ["oc", "claude", "agents"] {
            assert!(
                names.contains(&format!("{tag}-{kind}")),
                "{path}: {names:?}"
            );
        }
    }
    let (status, mcp) = request(address, "GET", "/api/v2/mcp", Some(LAUNCHER), None).await;
    assert_eq!(status, 200, "{mcp}");
    assert_eq!(mcp["shared-mcp"]["transport"], "ws");
    assert_eq!(mcp["oc-mcp"]["transport"], "sse");
    assert_eq!(mcp["oc-mcp"]["source"], "opencode");
    assert!(mcp.get("not-a-source").is_none());
    server.serve.abort();
}
