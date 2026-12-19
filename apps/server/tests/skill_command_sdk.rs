//! 通过生成的 `codeagent-sdk` 调用技能、命令、斜杠命令和会话命令的接口。
//!
//! TUI 的客户端由接口规范生成，走的是 `codeagent-sdk`。这里用同一个 SDK，在
//! 真实的 服务上把 v1 和 v2 两个客户端的方法各调用一遍，确认它们到达了对应的
//! 服务端路径，并且返回的内容正确。
//!
//! 生成的客户端只为规范中标记为“公开”的操作提供方法。v2 的技能详情和命令的
//! 详情、删除、全部命令，以及两个版本的斜杠命令中没有方法的部分，用 SDK 的
//! 底层请求方法加上生成的类型来调用；这里也覆盖了这一种调用方式。
//!
//! 与模型对话的测试需要配置了模型的服务，只有设置了 `CODEAGENT_SDK_LIVE_URL`
//! 和 `CODEAGENT_SDK_LIVE_TOKEN` 时才运行；未设置时直接通过，不做任何检查。
//!
//! 原生用户资产在显式数据目录；同时用临时 HOME 隔离兼容资产。
//! 环境变量及当前目录是进程级状态，测试之间用同一把锁串行执行。

use codeagent_sdk::{
    ApiOpError, ClientOptions, SdkError,
    types::internal::{
        requests::command::{CommandDeletePath, CommandDetailPath},
        requests::skill::SkillGetPath,
        responses::{
            command::{CommandDeleteResponse, CommandDetailData},
            skill::SkillDetailResponse,
        },
    },
    types::requests::{
        command::CommandListQuery,
        permission::{PermissionListQuery, PermissionReplyQuery, PermissionReplyRequest},
        prompt::{PromptAsyncRequest, SessionPromptAsyncQuery},
        session::{SessionCommandQuery, SessionMessagesQuery},
        skill::{SkillAddRequest, SkillListQuery},
    },
};
use core_bootstrap::LocalService;
use http::Method;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, path::PathBuf, time::Duration};
use tokio::{net::TcpStream, sync::Mutex};

const TOKEN: &str = "sdk-skill-command-fixture";
static SERIAL: Mutex<()> = Mutex::const_new(());

/// 运行期间 `USERPROFILE` / `HOME` 指向的临时目录，必须比服务活得久。
struct IsolatedHome {
    _directory: tempfile::TempDir,
}

impl IsolatedHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        // SAFETY: 调用方持有 `SERIAL`，同一时刻只有一个测试修改环境变量。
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
        // SAFETY: 同上。
        unsafe {
            std::env::remove_var("USERPROFILE");
            std::env::remove_var("HOME");
        }
    }
}

/// 项目级目录来自当前目录；把它切到临时目录，结束时恢复。
struct ProjectDir {
    previous: PathBuf,
    _directory: tempfile::TempDir,
}

impl ProjectDir {
    fn enter() -> Self {
        let previous = std::env::current_dir().unwrap();
        let directory = tempfile::tempdir().unwrap();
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

/// 一个正在运行、目录完全隔离的服务。Rust 按字段声明顺序 drop，所以锁放在
/// 最后：先停止服务、释放临时目录并恢复环境，最后才放行下一个测试。
struct Running {
    address: SocketAddr,
    serve: tokio::task::JoinHandle<std::io::Result<()>>,
    /// 服务的可写数据目录，必须比服务活得久。
    _data: tempfile::TempDir,
    _project: ProjectDir,
    _home: IsolatedHome,
    /// 持有到测试结束，保证同一时刻只有一个测试在改环境变量。
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Running {
    fn skills_dir(&self) -> PathBuf {
        self._data.path().join("skills")
    }

    fn commands_dir(&self) -> PathBuf {
        self._data.path().join("commands")
    }
}

async fn start(_serial: tokio::sync::MutexGuard<'static, ()>) -> Running {
    let home = IsolatedHome::new();
    let project = ProjectDir::enter();
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let serve = tokio::spawn(service.serve_until(std::future::pending()));
    // 等监听器开始接受连接后再发第一个请求。
    for _ in 0_u32..50 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Running {
        address,
        serve,
        _data: data,
        _home: home,
        _project: project,
        _serial,
    }
}

fn write_skill(root: &Path, name: &str, description: &str, body: &str) -> PathBuf {
    let file = root.join(name).join("SKILL.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
    file
}

fn write_command(root: &Path, name: &str, description: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(root).unwrap();
    let file = root.join(format!("{name}.md"));
    std::fs::write(
        &file,
        format!("---\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
    file
}

/// 等待目录的轮询把新写入的资产登记进斜杠注册表。
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

/// 由 JSON 构造生成的请求类型。没有值的字段不写进 JSON：这些类型的可选字段
/// 只接受“省略”，不接受 `null`。
fn typed<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

/// 把生成的返回类型转成 JSON，按字段名检查内容，不依赖 Rust 字段的拼写。
fn json_of<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// SDK 把 HTTP 错误转换成的状态码。
fn status_of(error: &ApiOpError) -> Option<u16> {
    match error {
        SdkError::Api { status, .. } | SdkError::HttpResponse { status, .. } => {
            Some(status.as_u16())
        }
        _ => None,
    }
}

/// 调用一个方法，并断言服务端以给定的状态码拒绝了它。
macro_rules! refused {
    ($call:expr, $status:expr) => {{
        let error = $call.await.expect_err("the call must be refused");
        assert_eq!(
            status_of(&error),
            Some($status),
            "{} must answer {}: {error:?}",
            stringify!($call),
            $status
        );
    }};
}

/// 对 v1 和 v2 的客户端各执行一遍同样的代码。两个客户端是不同的类型，不能
/// 放进同一个数组里遍历。
macro_rules! for_both {
    ($sdk:expr, $client:ident => $body:block) => {{
        {
            let $client = &$sdk.v1;
            $body
        }
        {
            let $client = &$sdk.v2;
            $body
        }
    }};
}

/// 两个版本的客户端，以及各自的底层请求客户端。
struct Sdk {
    v1: codeagent_sdk::v1::DataClient,
    v2: codeagent_sdk::v2::DataClient,
    /// v2 的底层请求客户端，路径以 `/api/v2` 为前缀。
    fetch: codeagent_sdk::FetchClient,
    /// v1 的底层请求客户端，路径以 `/api/v1` 为前缀。
    fetch_v1: codeagent_sdk::FetchClient,
}

/// 用底层请求客户端调用一个路径，返回状态码、解析后的响应正文和原始文本。
async fn raw(
    client: &codeagent_sdk::FetchClient,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value, String) {
    let response = client
        .request(method, path, None, body, None)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value, text)
}

impl Sdk {
    async fn connect(base_url: &str, token: &str) -> Self {
        let options = || {
            let mut options = ClientOptions::new(base_url, "app", "key");
            options.auth_token = Some(token.to_owned());
            options
        };
        Self {
            v1: codeagent_sdk::v1::create_code_agent_client_data(options())
                .await
                .unwrap(),
            v2: codeagent_sdk::v2::create_code_agent_client_data(options())
                .await
                .unwrap(),
            fetch: codeagent_sdk::v2::create_code_agent_client_fetch(options())
                .await
                .unwrap(),
            fetch_v1: codeagent_sdk::v1::create_code_agent_client_fetch(options())
                .await
                .unwrap(),
        }
    }

    async fn connect_to(address: SocketAddr) -> Self {
        Self::connect(&format!("http://{address}"), TOKEN).await
    }

    /// 用底层请求客户端调用一个 v2 路径。
    async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> (u16, Value, String) {
        raw(&self.fetch, method, path, body).await
    }

    /// 用生成的类型解析一个成功的 v2 响应。
    async fn parse<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let (status, _, text) = self.call(Method::GET, path, None).await;
        assert_eq!(status, 200, "GET {path}: {text}");
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("GET {path} answered {text}: {error}"))
    }

    /// 通过生成的 SDK 读取消息响应中的 data 列表。
    async fn messages(&self, session: &str) -> Value {
        let page = self
            .v1
            .session_messages(session, None::<&SessionMessagesQuery>)
            .await
            .unwrap();
        json_of(&page.data)
    }

    /// 通过 v1 的底层请求客户端创建会话，返回会话编号。
    async fn new_session(&self) -> String {
        let (status, session, text) =
            raw(&self.fetch_v1, Method::POST, "/session", Some(&json!({}))).await;
        assert_eq!(status, 200, "{text}");
        session["id"].as_str().unwrap().to_owned()
    }
}

/// 受理回执中的状态：任务已经开始，或者排在前一个任务之后等待。
fn is_accepted(receipt: &Value) -> bool {
    matches!(receipt["status"].as_str(), Some("started" | "queued"))
}

fn names(items: &Value) -> Vec<String> {
    items
        .as_array()
        .expect("the answer is an array")
        .iter()
        .filter_map(|item| item["name"].as_str().map(str::to_owned))
        .collect()
}

/// 给定角色的文本消息内容，按顺序排列。
fn message_texts(messages: &Value, role: &str) -> Vec<String> {
    messages
        .as_array()
        .expect("the messages are an array")
        .iter()
        .filter(|message| message["info"]["role"] == role)
        .flat_map(|message| {
            message["parts"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[tokio::test]
async fn every_skill_command_and_slash_command_operation_through_the_generated_sdk() {
    let _serial = SERIAL.lock().await;
    let server = start(_serial).await;
    let skill_file = write_skill(
        &server.skills_dir(),
        "deploy",
        "Ship the workspace",
        "Run the deploy.",
    );
    write_command(
        &server.commands_dir(),
        "release",
        "Cut a release",
        "Ship a release.",
    );
    settle().await;
    let sdk = Sdk::connect_to(server.address).await;

    // ---- 技能：v1 和 v2 的客户端都有这些方法 ----
    let listed_v1 = json_of(&sdk.v1.skill_list(None::<&SkillListQuery>).await.unwrap());
    let listed_v2 = json_of(&sdk.v2.skill_list(None::<&SkillListQuery>).await.unwrap());
    assert!(
        names(&listed_v1).contains(&"deploy".to_owned()),
        "{listed_v1}"
    );
    assert_eq!(names(&listed_v1), names(&listed_v2));

    for (id, expected) in [("deploy", true), ("not-installed", false)] {
        let query = typed(json!({ "id": id }));
        let v1 = sdk.v1.skill_exists(&query).await.unwrap();
        let v2 = sdk.v2.skill_exists(&query).await.unwrap();
        assert_eq!(json_of(&v1)["data"]["isExist"], json!(expected));
        assert_eq!(json_of(&v2)["data"]["isExist"], json!(expected));
    }

    for_both!(&sdk, client => {
        let disabled = client
            .skill_disable(&typed(json!({ "id": "deploy" })))
            .await
            .unwrap();
        assert_eq!(json_of(&disabled)["success"], json!(true));
        let enabled = client
            .skill_enable(&typed(json!({ "id": "deploy" })))
            .await
            .unwrap();
        assert_eq!(json_of(&enabled)["success"], json!(true));
    });

    for_both!(&sdk, client => {
        let validated = client
            .skill_validate(&typed(json!({ "filePath": skill_file.to_string_lossy() })))
            .await
            .unwrap();
        assert_eq!(json_of(&validated)["valid"], json!(true));
    });

    // 技能详情：v1 有公开的方法；v2 中是内部操作，用底层请求调用。
    let detail = json_of(
        &sdk.v1
            .skill_detail(&typed(json!({ "id": "deploy" })))
            .await
            .unwrap(),
    );
    assert_eq!(detail["info"]["name"], "deploy", "{detail}");
    assert_eq!(detail["content"], "Run the deploy.", "{detail}");
    let path = SkillGetPath {
        name: "deploy".to_owned(),
    };
    let detail: SkillDetailResponse = sdk.parse(&format!("/skill/{}", path.name)).await;
    let detail = json_of(&detail);
    assert_eq!(detail["success"], json!(true), "{detail}");
    assert_eq!(detail["data"]["id"], "deploy", "{detail}");
    assert_eq!(detail["data"]["content"], "Run the deploy.", "{detail}");
    let (status, _, _) = sdk.call(Method::GET, "/skill/not-installed", None).await;
    assert_eq!(status, 404, "a missing skill is not found through v2");

    // 删除：v1 和 v2 的客户端都有方法。两个客户端各删除一次同一个技能。
    let gone = write_skill(&server.skills_dir(), "gone", "To be removed", "Bye.");
    settle().await;
    for_both!(&sdk, client => {
        let removed = client
            .skill_remove(&typed(json!({ "id": "gone" })))
            .await
            .unwrap();
        assert_eq!(json_of(&removed)["success"], json!(true));
        assert!(!gone.exists(), "the file is taken away");
        // 删除后技能不存在了；再写一次，供另一个客户端删除。
        write_skill(&server.skills_dir(), "gone", "To be removed", "Bye.");
        settle().await;
    });

    // 添加技能：规范中是公开操作，服务端没有这个路由，两个客户端的方法都
    // 得到“路由不存在”。
    let add = typed::<SkillAddRequest>(json!({ "id": "probe", "scope": "user" }));
    // 两个版本都没有声明这个路径；插件路由经 declared-route 分发，
    // 未声明的路径统一回答 404，而不是按 `/skill/{name}` 推断 405。
    refused!(sdk.v1.skill_add(&add), 404_u16);
    refused!(sdk.v2.skill_add(&add), 404_u16);
    assert!(
        !server.skills_dir().join("probe").exists(),
        "no file is created"
    );

    // ---- 命令 ----
    let commands_v1 = json_of(
        &sdk.v1
            .command_list(None::<&CommandListQuery>)
            .await
            .unwrap(),
    );
    let commands_v2 = json_of(
        &sdk.v2
            .command_list(None::<&CommandListQuery>)
            .await
            .unwrap(),
    );
    assert_eq!(names(&commands_v1), names(&commands_v2));
    assert!(
        names(&commands_v1).contains(&"release".to_owned()),
        "{commands_v1}"
    );

    // v1 的公开方法。
    let every = json_of(&sdk.v1.command_list_all().await.unwrap());
    assert!(
        names(&every["commands"]).contains(&"release".to_owned()),
        "{every}"
    );
    let detail = json_of(&sdk.v1.command_detail("release").await.unwrap());
    assert_eq!(detail["name"], "release", "{detail}");
    assert_eq!(detail["description"], "Cut a release", "{detail}");
    refused!(sdk.v1.command_detail("not-registered"), 404_u16);

    // v2 的内部操作，用底层请求调用。
    let path = CommandDetailPath {
        command_id: "release".to_owned(),
    };
    let detail: CommandDetailData = sdk
        .parse(&format!("/command/{}/detail", path.command_id))
        .await;
    let detail = json_of(&detail);
    assert_eq!(detail["commandId"], "release", "{detail}");
    assert_eq!(detail["description"], "Cut a release", "{detail}");
    let (status, missing, _) = sdk
        .call(Method::GET, "/command/not-registered/detail", None)
        .await;
    assert_eq!(
        (status, missing),
        (200, Value::Null),
        "a missing command is null"
    );

    let (status, every, text) = sdk.call(Method::GET, "/command/all", None).await;
    assert_eq!(status, 200, "{text}");
    assert!(names(&every).contains(&"release".to_owned()), "{every}");

    let scratch = write_command(&server.commands_dir(), "scratch", "Scratch", "Body.");
    settle().await;
    let removed = json_of(&sdk.v1.command_remove("scratch").await.unwrap());
    assert_eq!(removed["success"], json!(true), "{removed}");
    assert!(!scratch.exists());
    refused!(sdk.v1.command_remove("scratch"), 404_u16);

    let scratch = write_command(&server.commands_dir(), "scratch", "Scratch", "Body.");
    settle().await;
    let path = CommandDeletePath {
        command_id: "scratch".to_owned(),
    };
    let (status, removed, text) = sdk
        .call(
            Method::DELETE,
            &format!("/command/{}", path.command_id),
            None,
        )
        .await;
    assert_eq!(status, 200, "{text}");
    let removed: CommandDeleteResponse = serde_json::from_value(removed).unwrap();
    assert!(
        removed.path.replace('\\', "/").ends_with("scratch.md"),
        "{}",
        removed.path
    );
    assert!(!scratch.exists());
    let (status, _, _) = sdk
        .call(
            Method::DELETE,
            &format!("/command/{}", path.command_id),
            None,
        )
        .await;
    assert_eq!(status, 404, "a missing command is not found through v2");

    // ---- 斜杠命令 ----
    let session = sdk.new_session().await;
    let listed = json_of(&sdk.v1.slash_command_list().await.unwrap());
    assert!(names(&listed).contains(&"release".to_owned()), "{listed}");
    let executed = json_of(
        &sdk.v1
            .slash_command_execute(&typed(json!({ "line": "/release", "session_id": session })))
            .await
            .unwrap(),
    );
    assert_eq!(executed["type"], "submit", "{executed}");
    assert_eq!(executed["content"], "Ship a release.", "{executed}");

    let (status, listed, text) = sdk.call(Method::GET, "/slash-command", None).await;
    assert_eq!(status, 200, "{text}");
    assert!(names(&listed).contains(&"release".to_owned()), "{listed}");
    let (status, executed, text) = sdk
        .call(
            Method::POST,
            "/slash-command/execute",
            Some(&json!({ "line": "/release", "session_id": session })),
        )
        .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(executed["content"], "Ship a release.", "{executed}");

    server.serve.abort();
}

/// 会话命令作为提示词提交时返回受理回执。生成的 SDK 目前只支持消息响应。
#[tokio::test]
async fn known_mismatches_between_the_contract_and_the_server() {
    let _serial = SERIAL.lock().await;
    let server = start(_serial).await;
    write_command(
        &server.commands_dir(),
        "release",
        "Cut a release",
        "Ship a release.",
    );
    settle().await;
    let sdk = Sdk::connect_to(server.address).await;
    let session = sdk.new_session().await;
    let error = sdk
        .v2
        .session_command(
            &session,
            None::<&SessionCommandQuery>,
            &typed(json!({ "command": "release", "arguments": "" })),
        )
        .await
        .expect_err("see the comment above");
    assert!(
        matches!(error, SdkError::Json(_)),
        "the receipt of a session command can be read now, so switch the conversation test back to the typed method: {error:?}"
    );

    server.serve.abort();
}

/// 创建会话、发送提示词、会话命令、读取消息和权限审批，都是 TUI 对话时经由
/// SDK 调用的操作。
#[tokio::test]
async fn the_conversation_operations_through_the_generated_sdk() {
    let _serial = SERIAL.lock().await;
    let server = start(_serial).await;
    write_command(
        &server.commands_dir(),
        "release",
        "Cut a release",
        "Ship a release.",
    );
    settle().await;
    let sdk = Sdk::connect_to(server.address).await;

    // 生成的 SDK 未暴露会话创建方法，两个版本都通过底层请求访问兼容路由。
    let session = sdk.new_session().await;
    let (status, session_v2, answer) = sdk.call(Method::POST, "/session", Some(&json!({}))).await;
    assert_eq!(status, 200, "{answer}");
    assert!(session_v2["id"].as_str().is_some_and(|id| !id.is_empty()));

    // 会话命令：TUI 把用户输入的 `/名称` 发到这里。服务端返回任务的受理回执，
    // 生成的客户端目前无法解析它，见
    // `known_mismatches_between_the_contract_and_the_server`，所以这里用底层请求。
    let (status, accepted, answer) = sdk
        .call(
            Method::POST,
            &format!("/session/{session}/command"),
            Some(&json!({ "command": "release", "arguments": "" })),
        )
        .await;
    assert_eq!(status, 202, "{answer}");
    assert!(is_accepted(&accepted), "{accepted}");

    // 发送提示词由 v2 的客户端提交。这里的服务没有配置模型，所以只确认受理。
    let prompt: PromptAsyncRequest =
        typed(json!({ "parts": [{ "type": "text", "text": "只回复一个词：pong" }] }));
    let accepted = sdk
        .v2
        .session_prompt_async(&session, None::<&SessionPromptAsyncQuery>, &prompt)
        .await
        .unwrap();
    assert!(is_accepted(&json_of(&accepted)));

    // 读取消息：会话命令提交的正文和提示词都会写入会话。消息在任务开始执行时
    // 才写入，所以等待它们出现。
    let mut messages = Value::Null;
    for _ in 0_u32..40 {
        messages = sdk.messages(&session).await;
        let user_texts = message_texts(&messages, "user");
        let has_body = user_texts
            .iter()
            .any(|text| text.contains("Ship a release."));
        let has_prompt = user_texts.iter().any(|text| text.contains("pong"));
        if has_body && has_prompt {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let user_texts = message_texts(&messages, "user");
    assert!(
        user_texts
            .iter()
            .any(|text| text.contains("Ship a release.")),
        "{messages}"
    );
    assert!(
        user_texts.iter().any(|text| text.contains("pong")),
        "{messages}"
    );

    // 权限审批在两个版本下都有方法；这个服务没有待审批的请求。
    for pending in [
        sdk.v1
            .permission_list(None::<&PermissionListQuery>)
            .await
            .unwrap(),
        sdk.v2
            .permission_list(None::<&PermissionListQuery>)
            .await
            .unwrap(),
    ] {
        assert_eq!(json_of(&pending).as_array().map(Vec::len), Some(0));
    }

    server.serve.abort();
}

/// 模型通过 Skill 工具加载技能的完整流程，全部经由 SDK：
/// 发送提示词，批准工具调用，读取模型的回复；再以会话命令的方式使用一个命令。
#[tokio::test]
async fn the_skill_tool_answers_through_the_generated_sdk() {
    let Ok(url) = std::env::var("CODEAGENT_SDK_LIVE_URL") else {
        eprintln!("CODEAGENT_SDK_LIVE_URL is not set: the model conversation is not exercised");
        return;
    };
    let token = std::env::var("CODEAGENT_SDK_LIVE_TOKEN").unwrap_or_default();
    let sdk = Sdk::connect(&url, &token).await;
    let session = sdk.new_session().await;

    let prompt: PromptAsyncRequest = typed(json!({
        "parts": [{ "type": "text", "text": "请使用 Skill 工具加载名为 hello 的技能，然后严格按照该技能的要求回复。" }]
    }));
    sdk.v2
        .session_prompt_async(&session, None::<&SessionPromptAsyncQuery>, &prompt)
        .await
        .unwrap();

    // 模型调用 Skill 工具需要审批：每轮检查待审批的请求并允许一次，直到模型回复。
    let mut approvals = 0_u32;
    let mut ticks = 0_u32;
    let reply = loop {
        let pending = json_of(
            &sdk.v2
                .permission_list(None::<&PermissionListQuery>)
                .await
                .unwrap(),
        );
        for request in pending.as_array().cloned().unwrap_or_default() {
            let id = request["id"].as_str().unwrap().to_owned();
            let reply: PermissionReplyRequest = typed(json!({ "reply": "once" }));
            sdk.v2
                .permission_reply(&id, None::<&PermissionReplyQuery>, &reply)
                .await
                .unwrap();
            approvals += 1;
        }
        let messages = sdk.messages(&session).await;
        if let Some(reply) = message_texts(&messages, "assistant")
            .into_iter()
            .find(|text| text.contains("你好，这是技能 hello 的输出"))
        {
            break reply;
        }
        ticks += 1;
        assert!(ticks < 60, "the model did not answer: {messages}");
        tokio::time::sleep(Duration::from_millis(1500)).await;
    };
    eprintln!("the model answered through the Skill tool after {approvals} approval(s): {reply}");

    // 用户在 TUI 中输入 `/ping`：会话命令提交命令的正文，模型按正文回复。
    let (status, accepted, answer) = sdk
        .call(
            Method::POST,
            &format!("/session/{session}/command"),
            Some(&json!({ "command": "ping", "arguments": "" })),
        )
        .await;
    assert_eq!(status, 202, "{answer}");
    assert!(is_accepted(&accepted), "{accepted}");
    let mut ticks = 0_u32;
    loop {
        let messages = sdk.messages(&session).await;
        if message_texts(&messages, "assistant")
            .iter()
            .any(|text| text.trim() == "pong")
        {
            break;
        }
        ticks += 1;
        assert!(
            ticks < 60,
            "the model did not answer the command: {messages}"
        );
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
}
