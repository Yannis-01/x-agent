//! 通过真实服务黑盒验证附件注入的整条链路。起真实的 `LocalService`（全部内置插件、真实转录落盘、
//! 真实技能目录），模型是一个记录请求内容的回环服务。之后只经公开的接口驱动：会话服务建立会话，
//! Agent 运行时跑一轮对话，再从四个面核对同一个附件——发给模型的请求、磁盘上的会话文件、
//! 消息接口和 `/context` 查询。
//!
//! 覆盖的提供方都是真实插件：
//!
//! | 附件 | 提供方 | 注入面 | 落盘 |
//! |---|---|---|---|
//! | `skill_listing` | extension-context（技能清单） | 请求级静态段 | 否 |
//! | `date_change` | context-attachments（首日 / 跨日日期提醒） | 写入会话的静音附件 | 是 |
//! | `team_context` | agent-coordination（团队名册） | 请求级静态段 | 否 |
//! | `teammate_heartbeat_status` | agent-coordination（成员存活状态） | 写入会话的附件 | 是 |
//!
//! 两个约定：
//!
//! - 回环连接按内核协议应答，带工具的请求到不了它。本文件只验证附件的注入，所以给每个代理实例
//!   一个空白的工具名单，模型请求里不带工具。
//! - 团队经协调器的接口建立（与 `TeamCreate`、`Agent` 两个工具走同一条路径），成员的第一轮工作
//!   随之开始；只把档案写在磁盘上时，名册不会进入领队的请求。

use agent_coordination_contracts::AgentCoordinationService;
use agent_coordination_contracts::subagent::CallerContext;
use agent_coordination_contracts::team::{AgentTeam, CreateMemberRequest, CreateTeamRequest};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, AgentPresenter, Prompt, RunAgentRequest, SubmissionOutcome, ToolPolicy,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use context_management_contracts::session::CreateSessionParams;
use context_management_contracts::session::service::SessionService;
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{ModelRef, PluginId, SessionId};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

const AUTH: &str = "local-attachment-injection-test";
const SESSION: &str = "00000000-0000-4000-8000-0000000000a1";
/// 团队用例的领队会话。跨日通知按会话标识记在进程内的状态里，两个用例共用一个标识时，
/// 后跑的用例不会再收到通知，所以各用各的会话。
const TEAM_LEADER_SESSION: &str = "00000000-0000-4000-8000-0000000000a2";
/// 领队代理的标识。
const LEADER_AGENT: &str = "a";
const PROMPT: &str = "hello";
const DEADLINE: Duration = Duration::from_secs(60);

/// 技能清单附件的开头说明，与 extension-context 渲染清单时使用的一致。
const LISTING_HEADER: &str = "可用扩展（技能与命令）";
/// 日期提醒的正文开头：会话创建写首日日期，跨日写变化通知，正文都以这句开头。
const DATE_NOTICE: &str = "Today's date is";
/// 日期提醒面向模型时追加的约束：不要向用户复述这次系统注入。
const DATE_REMINDER_NOTICE: &str =
    "DO NOT mention this to user explicitly because they are already aware.";
/// 团队名册附件的开头。
const ROSTER_HEADER: &str = "Team context (the member roster the leader sees every turn):";
/// 成员存活状态附件的开头。
const HEARTBEAT_HEADER: &str = "Teammate heartbeat status:";

/// 回环连接默认使用非流式的 Chat Completions 协议：回复是一份 JSON。
const REPLY: &str = concat!(
    "{\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}],",
    "\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}",
);

/// 扩展配置目录：其下的 `skills/blackbox-skill` 是一个真实的技能文件。扩展上下文插件在挂载时
/// 读取这个环境变量，所以它在第一个用例启动服务之前设置一次，两个用例共用同一个目录。
static ASSETS: LazyLock<Arc<tempfile::TempDir>> = LazyLock::new(|| {
    let directory = tempfile::tempdir().unwrap();
    let skill = directory.path().join("skills").join("blackbox-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: blackbox-skill\ndescription: Verify the attachment pipeline end to end.\n---\nDo nothing.\n",
    )
    .unwrap();
    // SAFETY: 只有本测试程序读写这个变量，并且只在任何服务启动之前写入一次。
    unsafe { std::env::set_var("CODEAGENT3_ADDITIONAL_ASSETS_DIR", directory.path()) };
    Arc::new(directory)
});

/// 记录回环模型服务收到的每一次请求。
#[derive(Default)]
struct ModelCalls(Mutex<Vec<Value>>);

/// 在本进程里应答模型请求：记下请求体，固定回复一句 `ok`。
async fn serve_model(listener: TcpListener, calls: Arc<ModelCalls>) {
    while let Ok((socket, _)) = listener.accept().await {
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            if let Err(error) = answer(socket, &calls).await {
                eprintln!("the loopback model could not answer a request: {error}");
            }
        });
    }
}

async fn answer(socket: TcpStream, calls: &ModelCalls) -> io::Result<()> {
    let mut socket = socket;
    // 请求体可能已经随着请求头进入缓冲区，所以请求头和请求体从同一个读取器里读。
    let body = {
        let mut reader = BufReader::new(&mut socket);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        if line.trim_end() != "POST /v1/chat/completions HTTP/1.1" {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        let mut length = None;
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?,
                );
            }
        }
        let mut body =
            vec![0_u8; length.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?];
        reader.read_exact(&mut body).await?;
        body
    };
    if let Ok(value) = serde_json::from_slice::<Value>(&body) {
        calls.0.lock().unwrap().push(value);
    }
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{REPLY}",
        REPLY.len()
    );
    socket.write_all(response.as_bytes()).await?;
    socket.flush().await
}

#[derive(Default)]
struct Probe(Mutex<Option<PluginRunContext>>);

/// 只用来拿到运行时里的服务句柄。
struct ProbePlugin;

impl Plugin for ProbePlugin {
    type Config = Arc<Probe>;
    type Input = Arc<Probe>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.attachment-injection-blackbox-probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<AgentCoordinationService>()
            .optional::<SessionService>()
            .optional::<AgentRuntimeService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        probe: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        *probe.0.lock().unwrap() = Some(ctx);
        Ok(())
    }
}

impl Probe {
    fn sessions(&self) -> Arc<SessionService> {
        self.service::<SessionService>()
    }

    fn runtime(&self) -> Arc<AgentRuntimeService> {
        self.service::<AgentRuntimeService>()
    }

    fn team(&self) -> Arc<dyn AgentTeam> {
        Arc::clone(&self.service::<AgentCoordinationService>().team)
    }

    fn service<S: cordis_rs::Service + 'static>(&self) -> Arc<S> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .expect("the probe plugin is active")
            .service_snapshot::<S>()
            .expect("the service is published")
    }
}

struct Running {
    directory: Arc<tempfile::TempDir>,
    probe: Arc<Probe>,
    calls: Arc<ModelCalls>,
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<io::Result<()>>,
    model: tokio::task::JoinHandle<()>,
}

/// 起真实服务：全部内置插件、真实的技能目录、记录请求的回环模型。
async fn start() -> Running {
    LazyLock::force(&ASSETS);
    let directory = Arc::new(tempfile::tempdir().unwrap());
    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.attachment-injection-blackbox-probe"),
            ProbePlugin,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
    let state = handle.settle().await.unwrap().state;
    assert_eq!(state, FiberState::Active, "the probe plugin did not start");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let calls = Arc::new(ModelCalls::default());
    let route =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "model-a", Some("key-a"))
            .unwrap()
            .with_dispatch_fingerprint(None);
    let model = tokio::spawn(serve_model(listener, Arc::clone(&calls)));
    let catalog = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };

    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let address = service.local_addr().unwrap();
    let server = tokio::spawn(service.serve_with_model_catalog(catalog, gateway, async {
        let _ = stopped.await;
    }));
    // 服务开始监听后会话路由仍在装配；等列表接口可用后再发送业务请求。
    let ready = tokio::time::Instant::now() + DEADLINE;
    loop {
        if let (200, _) = request(address, "GET", "/api/v1/session").await {
            break;
        }
        assert!(
            tokio::time::Instant::now() < ready,
            "the session routes are not served"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Running {
        directory,
        probe,
        calls,
        address,
        stop: Some(stop),
        server,
        model,
    }
}

/// 一次跑完的对话：本轮开始之前回环模型服务已收到的请求数，以及运行报告的文字形式。
struct Turn {
    since: usize,
    report: String,
}

impl Running {
    /// 建一个工作目录为服务数据目录的会话，标识由调用方给出。
    async fn create_session(&self, id: &str) -> SessionId {
        let session_id = SessionId::from(id);
        self.probe
            .sessions()
            .api
            .create_session(CreateSessionParams {
                session_id: Some(session_id.clone()),
                cwd: Some(self.directory.path().to_path_buf()),
                ..Default::default()
            })
            .await
            .expect("the session is created");
        session_id
    }

    /// 团队端口：经协调器建立团队和成员，与 `TeamCreate`、`Agent` 两个工具走同一条路径。
    fn team(&self) -> Arc<dyn AgentTeam> {
        self.probe.team()
    }

    /// 以领队代理跑一轮对话并等到结束。
    async fn run_turn(&self, session_id: &SessionId) -> Turn {
        // 回环连接按内核协议应答，不带工具的请求才会到达它；本文件只验证附件的注入，
        // 所以给实例一个空白的工具名单。
        let options = AgentOptions {
            presenter: agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
                tool_policy: Some(ToolPolicy {
                    allow: Some(Vec::new()),
                    deny: Vec::new(),
                    ..ToolPolicy::default()
                }),
                ..Default::default()
            },
            ..AgentOptions::new(LEADER_AGENT.into(), "assistant")
        };
        let since = self.calls.0.lock().unwrap().len();
        let runtime = self.probe.runtime();
        let receipt = runtime
            .api
            .run_agent(RunAgentRequest::new(
                session_id.clone(),
                Prompt::text(PROMPT),
                options,
            ))
            .await
            .expect("the run is accepted");
        let report = runtime
            .api
            .wait_submission(session_id, &receipt.submission_id);
        let report = tokio::time::timeout(DEADLINE, report)
            .await
            .expect("the run finishes in time")
            .expect("the run finishes");
        assert!(
            matches!(report.outcome, SubmissionOutcome::Executed(_)),
            "the turn executes to the end: {report:?}"
        );
        Turn {
            since,
            report: format!("{report:?}"),
        }
    }

    /// 本轮对话发给模型的那一次请求里的用户侧文本，按请求里的顺序。
    ///
    /// 会话标题等辅助请求也带着本轮的输入，但用户侧只有这一条文本；对话请求里还有请求级的
    /// 静态段，组装期收集到的附件可以排在本轮输入之后。只在本轮开始之后收到的请求里找。
    fn user_texts_of_the_turn(&self, turn: &Turn) -> Vec<String> {
        let calls = self.calls.0.lock().unwrap();
        let received = &calls[turn.since.min(calls.len())..];
        let call = received
            .iter()
            .rev()
            .find(|call| {
                let texts = user_texts(call);
                texts.iter().any(|text| text == PROMPT)
                    && texts.iter().any(|text| text.starts_with(LISTING_HEADER))
            })
            .unwrap_or_else(|| {
                panic!(
                    "the turn reaches the model: {:?}\n{}",
                    received.iter().map(describe_call).collect::<Vec<_>>(),
                    turn.report
                )
            });
        user_texts(call)
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = tokio::time::timeout(DEADLINE, self.server).await;
        self.model.abort();
    }
}

/// 一次模型请求的概要：各条消息的角色和用户侧文本的开头，供断言失败时阅读。
fn describe_call(call: &Value) -> Value {
    json!({
        "roles": call["messages"]
            .as_array()
            .map(|messages| {
                messages
                    .iter()
                    .map(|message| message["role"].as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        "users": user_texts(call)
            .iter()
            .map(|text| text.chars().take(40).collect::<String>())
            .collect::<Vec<_>>(),
    })
}

/// 一次模型请求里用户侧的文本，按请求里的顺序。
fn user_texts(call: &Value) -> Vec<String> {
    call["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["role"] == "user")
                .map(|message| content_text(&message["content"]))
                .collect()
        })
        .unwrap_or_default()
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

async fn request(address: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let (status, body) = tokio::time::timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap();
    (status, body)
}

/// 会话文件：数据目录下以会话标识命名的 JSONL 文件。
fn session_file(root: &Path, session: &SessionId) -> PathBuf {
    let name = format!("{session}.v2.jsonl");
    fn find(directory: &Path, name: &str, depth: usize) -> Option<PathBuf> {
        if depth > 6 {
            return None;
        }
        for entry in std::fs::read_dir(directory).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name, depth + 1) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|file| file == name) {
                return Some(path);
            }
        }
        None
    }
    find(root, &name, 0).unwrap_or_else(|| panic!("the session file of {session} is on disk"))
}

/// 会话文件里的全部条目行，已剥离版本头。
fn disk_entries(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("the session file exists")
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line is JSON"))
        .skip_while(|entry: &Value| entry["type"] == "format")
        .collect()
}

/// 磁盘上指定提供方类型的附件条目：提供方类型与载荷都在条目内层的 `message` 里。
fn attachments<'a>(entries: &'a [Value], subtype: &str) -> Vec<&'a Value> {
    entries
        .iter()
        .filter(|entry| entry["type"] == "attachment" && entry["message"]["type"] == subtype)
        .map(|entry| &entry["message"])
        .collect()
}

/// 消息接口里每条消息的文本片段，按消息顺序。
async fn message_texts(running: &Running, session_id: &SessionId) -> Vec<(String, String)> {
    let (status, body) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{session_id}/message"),
    )
    .await;
    assert_eq!(status, 200, "the message endpoint answers: {body}");
    body["data"]
        .as_array()
        .expect("data is an array")
        .iter()
        .map(|message| {
            let parts = message["parts"]
                .as_array()
                .expect("every message carries its parts");
            let texts = parts
                .iter()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (
                message["info"]["role"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                texts,
            )
        })
        .collect()
}

/// `/context` 查询里列出的附件类型。
async fn context_attachment_types(running: &Running, session_id: &SessionId) -> Vec<String> {
    let (status, body) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{session_id}/context"),
    )
    .await;
    assert_eq!(status, 200, "the context endpoint answers: {body}");
    body["attachments"]
        .as_array()
        .expect("attachments is an array")
        .iter()
        .filter_map(|attachment| attachment["type"].as_str())
        .map(str::to_owned)
        .collect()
}

/// 技能清单只进入模型请求；跨日通知进入模型请求、会话文件与 `/context` 查询，静音后不出现在
/// 消息接口。
#[tokio::test]
async fn skill_listing_and_date_notice_reach_the_model_and_the_session_surfaces() {
    let running = start().await;
    let session_id = running.create_session(SESSION).await;
    // create 返回前订阅方已完成：日期附件已经落盘，随后首轮的写入不会再与它抢修订。
    let created_entries = disk_entries(&session_file(running.directory.path(), &session_id));
    assert_eq!(
        attachments(&created_entries, "date_change").len(),
        1_usize,
        "create 返回前日期附件已落盘: {created_entries:?}"
    );
    let turn = running.run_turn(&session_id).await;

    // 模型请求：技能清单是请求级的静态段，排在会话消息之前；跨日通知按会话消息进入请求；
    // 用户输入排在最后。
    let texts = running.user_texts_of_the_turn(&turn);
    let listing = texts
        .iter()
        .position(|text| text.starts_with(LISTING_HEADER))
        .unwrap_or_else(|| panic!("the skill listing is in the request: {texts:?}"));
    assert!(
        texts[listing].contains("`/blackbox-skill`"),
        "the listing names the skill: {}",
        texts[listing]
    );
    let notice = texts
        .iter()
        .position(|text| text.contains(DATE_NOTICE))
        .unwrap_or_else(|| panic!("the date notice is in the request: {texts:?}"));
    assert!(
        texts[notice].starts_with("<system-reminder>"),
        "日期提醒面向模型时被 system-reminder 包裹: {}",
        texts[notice]
    );
    assert!(
        texts[notice].contains(DATE_REMINDER_NOTICE),
        "日期提醒强调不要向用户复述: {}",
        texts[notice]
    );
    assert_eq!(
        texts.last().map(String::as_str),
        Some(PROMPT),
        "the prompt is the last message: {texts:?}"
    );
    assert!(
        listing < notice && notice + 1 < texts.len(),
        "static sections come first, then the session messages, then the prompt: {texts:?}"
    );

    // 会话文件：init 条目在最前；跨日通知是一条带文本片段类型的附件条目；技能清单不落盘。
    let entries = disk_entries(&session_file(running.directory.path(), &session_id));
    assert_eq!(
        (entries[0]["type"].as_str(), entries[0]["subtype"].as_str()),
        (Some("system"), Some("init")),
        "the init entry comes first: {entries:?}"
    );
    let notices = attachments(&entries, "date_change");
    assert_eq!(notices.len(), 1_usize, "{entries:?}");
    assert_eq!(notices[0]["partKind"], "text", "{}", notices[0]);
    assert!(
        notices[0]["content"]
            .as_str()
            .is_some_and(|content| content.starts_with(DATE_NOTICE)),
        "{}",
        notices[0]
    );
    assert!(
        notices[0]["content"]
            .as_str()
            .is_some_and(|content| !content.contains("system-reminder")),
        "落盘正文保持纯文本，包裹只发生在模型侧: {}",
        notices[0]
    );
    assert!(
        attachments(&entries, "skill_listing").is_empty(),
        "the skill listing is request-level and is not persisted: {entries:?}"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["isUserPrompt"] == true && entry["message"]["content"] == PROMPT),
        "the prompt is on disk: {entries:?}"
    );

    // 消息接口：跨日通知是静音附件，不让界面感知；技能清单不在消息列表里。
    let messages = message_texts(&running, &session_id).await;
    assert!(
        messages.iter().all(|(_, text)| !text.contains(DATE_NOTICE)),
        "the muted date notice is not listed: {messages:?}"
    );
    assert!(
        messages.iter().any(|(_, text)| text == PROMPT),
        "the prompt is listed: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .all(|(_, text)| !text.contains(LISTING_HEADER)),
        "the skill listing is not a session message: {messages:?}"
    );

    // `/context` 查询：附件分类里有跨日通知，没有技能清单。
    let types = context_attachment_types(&running, &session_id).await;
    assert_eq!(types, ["date_change"]);

    running.stop().await;
}

/// 团队名册只进入模型请求；成员存活状态同时进入模型请求、会话文件、消息接口和 `/context`
/// 查询。团队经协调器的接口建立：本用例的会话是领队，队里有一名成员，成员的第一轮工作随之开始。
#[tokio::test]
async fn team_roster_and_heartbeat_reach_the_model_and_the_session_surfaces() {
    let running = start().await;
    let session_id = running.create_session(TEAM_LEADER_SESSION).await;
    let team = running.team();
    let leader = CallerContext {
        session_id: session_id.clone(),
        agent_id: LEADER_AGENT.to_owned().into(),
        agent_type: None,
    };
    let created = team
        .create_team(CreateTeamRequest {
            name: "blackbox-team".into(),
            description: Some("attachment black box".into()),
            session_id: session_id.clone(),
            leader_agent_id: leader.agent_id.clone(),
            teammate_mode: None,
        })
        .await
        .expect("the team is created");
    team.create_member(CreateMemberRequest {
        team_name: created.name.clone(),
        member_name: "scout".into(),
        task_prompt: "look around and report".into(),
        model: None,
        cwd: None,
        force_plan: false,
        permission_mode: None,
        caller: leader,
    })
    .await
    .expect("the member is created");
    let (status, listed) = request(running.address, "GET", "/api/v2/team").await;
    assert_eq!(status, 200, "the team is listed: {listed}");
    assert_eq!(listed[0]["name"], created.name, "{listed}");

    let turn = running.run_turn(&session_id).await;

    // 模型请求：名册是请求级的静态段，存活状态按会话消息进入请求。
    let texts = running.user_texts_of_the_turn(&turn);
    let roster = texts
        .iter()
        .position(|text| text.starts_with(ROSTER_HEADER))
        .unwrap_or_else(|| panic!("the roster is in the request: {texts:?}"));
    assert!(texts[roster].contains("scout"), "{}", texts[roster]);
    let heartbeat = texts
        .iter()
        .position(|text| text.starts_with(HEARTBEAT_HEADER))
        .unwrap_or_else(|| panic!("the heartbeat status is in the request: {texts:?}"));
    assert!(texts[heartbeat].contains("scout"), "{}", texts[heartbeat]);
    assert!(roster < heartbeat, "{texts:?}");

    // 会话文件：存活状态落盘，名册不落盘。
    let entries = disk_entries(&session_file(running.directory.path(), &session_id));
    let statuses = attachments(&entries, "teammate_heartbeat_status");
    assert_eq!(statuses.len(), 1_usize, "{entries:?}");
    assert_eq!(statuses[0]["partKind"], "text", "{}", statuses[0]);
    assert!(
        attachments(&entries, "team_context").is_empty(),
        "the roster is request-level and is not persisted: {entries:?}"
    );

    // 消息接口与 `/context` 查询。
    let messages = message_texts(&running, &session_id).await;
    assert!(
        messages
            .iter()
            .any(|(role, text)| role == "user" && text.starts_with(HEARTBEAT_HEADER)),
        "the heartbeat status is listed: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .all(|(_, text)| !text.starts_with(ROSTER_HEADER)),
        "the roster is not a session message: {messages:?}"
    );
    let types = context_attachment_types(&running, &session_id).await;
    assert_eq!(types, ["date_change", "teammate_heartbeat_status"]);

    running.stop().await;
}
