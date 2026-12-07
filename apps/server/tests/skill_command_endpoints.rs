//! 通过真实 TCP socket 测试 skill / command / slash-command 端点。
//!
//! `core-bootstrap` 里的路由级测试使用 `tower::oneshot`，跳过了 TCP、
//! HTTP 组帧和真实的 JSON 编解码。本套件以客户端的方式驱动真实的
//! `LocalService`，从而证明端点已接入生产组合根并能正确讲线协议。
//!
//! 服务只接收数据目录，用户级的技能和命令目录仍从 `USERPROFILE` / `HOME`
//! 推导。本套件会发送删除请求并提交 Turn，因此启动前把这两个变量指向
//! 测试自己的临时目录，绝不触碰开发者机器上真实的 `~/.cac`。
//! 环境变量是进程级的，所以四个测试用同一把锁串行执行。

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
struct IsolatedHome(tempfile::TempDir);

impl IsolatedHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        // SAFETY: 调用方持有 `SERIAL`，本二进制内没有其他线程在此刻读写环境变量；
        // 服务在 `drop` 之前已停止，不会读到被恢复后的值。
        unsafe {
            std::env::set_var("USERPROFILE", directory.path());
            std::env::set_var("HOME", directory.path());
        }
        Self(directory)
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
    /// 用户级技能和命令目录的根，代替真实的 `~/.cac`。
    _home: IsolatedHome,
    /// 持有到测试结束，保证同一时刻只有一个测试在改环境变量。
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Running {
    /// 隔离的用户级技能目录（`<home>/.cac/skills`）。测试在这里写入夹具，
    /// 服务每次查询都会重新扫描，所以启动后写入也能被看到。
    fn user_skills_dir(&self) -> std::path::PathBuf {
        self._home.0.path().join(".cac").join("skills")
    }

    /// 隔离的用户级命令目录（`<home>/.cac/commands`）。
    fn user_commands_dir(&self) -> std::path::PathBuf {
        self._home.0.path().join(".cac").join("commands")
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
        // SAFETY: 当前目录同样是进程级状态；调用方持有 `SERIAL`。
        unsafe {
            std::env::set_current_dir(directory.path()).unwrap();
        }
        Self {
            previous,
            _directory: directory,
        }
    }
}

impl Drop for ProjectDir {
    fn drop(&mut self) {
        // SAFETY: 同上。
        unsafe {
            let _ = std::env::set_current_dir(&self.previous);
        }
    }
}

/// 调用方先取 `SERIAL`，再把它传入：守卫随 `Running` 一起存活到测试结束，
/// 所以环境变量和当前目录在整个服务运行期间都只属于这一个测试。
async fn start(_serial: tokio::sync::MutexGuard<'static, ()>) -> Running {
    let home = IsolatedHome::new();
    let project = ProjectDir::enter();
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
    for _ in 0..50 {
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
        _serial,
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
    assert_eq!(body["code"], "not_found");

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
    assert_eq!(body["code"], "validation");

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
#[tokio::test]
async fn the_server_puts_the_available_assets_into_every_request() {
    use context_management_contracts::context::context_attachments::{
        AttachmentContext, AttachmentType, CollectType, ContextAttachmentsApi,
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
        context_window: 0,
        model: core_contracts::ModelRef {
            provider_id: "test-provider".into(),
            model_id: "test-model".into(),
        },
    };
    let listing = attachments
        .api
        .static_attachments(&request)
        .into_iter()
        .filter(|attachment| attachment.r#type == AttachmentType::SkillListing)
        .map(|attachment| {
            attachment
                .content
                .downcast_ref::<String>()
                .cloned()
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
    let unknown_session = client
        .slash_command_execute(&dto(
            json!({"line":"/release","session_id":"skill-command-smoke-session"}),
        ))
        .await;
    assert_eq!(status_of(&unknown_session), 404, "{unknown_session:?}");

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
/// 加载技能和命令正文的逻辑由 `skill-tool` 自己的测试覆盖。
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
