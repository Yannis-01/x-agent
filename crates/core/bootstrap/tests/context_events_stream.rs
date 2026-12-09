//! 通过真实的 HTTP 事件流做黑盒验证：会话与消息的领域事件经组合根映射为 SSE 通知，帧上的
//! 载荷必须符合 `core-wire` 为对应事件定义的结构。
//!
//! 测试挂一个探针插件取得存储服务、`SessionService`、`SessionMetaService`、事件总线和 Cordis
//! 上下文，用它们触发真实的会话操作或直接发布领域事件，再像客户端一样从 `GET /api/v1/event`
//! 读取帧。每一帧去掉事件流附加的路由字段（`directory`）后，都必须能解码成
//! `core-wire` 为这类事件定义的结构。
//! 会话由会话插件建立（`POST /api/v1/session` 走的同一条路径）：只有建立会话才产生对外的
//! `session.created`，恢复已有会话不产生，但会话之后的事件照常到达事件流。
use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
use context_management_contracts::session::file_backup::FileHistoryUpdatedPayload;
use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::session_revert::events::SessionRevertedEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionMetaService, SessionMetaTitleService, SessionService,
};
use context_management_contracts::session::session_meta::SetSessionMetaParams;
use context_management_contracts::session::session_meta_title::TitleSource;
use context_management_contracts::session::session_revert::SessionRevertedPayload;
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageBlock, MessageId, MessageKind, MessageRange,
    MessageRevision, MessageRole, SessionClosedPayload,
};
use context_management_contracts::session_management::compact::{
    CompactBoundary, CompactTrigger, CompactionEndReason, CompactionEnded, CompactionStarted,
    SessionCompacted,
};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactionEndedEvent, CompactionStartedEvent, SessionCompactedEvent,
};
use cordis_rs::{Event, FiberState, InjectSpec, Plugin, PluginRunContext, Service};
use core_bootstrap::LocalService;
use core_contracts::{ModelRef, PluginId, SessionId, TurnId};
use core_wire::events::message::{
    AssistantMessageRole, EventMessageCreated, EventMessageCreatedPropertiesInfo,
    EventMessagePartDelta, EventMessagePartDeltaProperties, EventMessagePartUpdated,
    EventMessagePartUpdatedProperties, EventMessageUpdated, EventMessageUpdatedPropertiesInfo,
    Part, TextPart, TextPartTime, TextPartType,
};
use core_wire::events::session::{
    EventSessionCompacted, EventSessionCreated, EventSessionCreatedProperties,
    EventSessionNextCompactionEnded, EventSessionNextCompactionEndedPropertiesReason,
    EventSessionNextCompactionStarted, EventSessionNextCompactionStartedPropertiesReason,
    EventSessionUpdated, EventSessionUpdatedProperties,
};
use core_wire::requests::prompt::PermissionModeInput;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::oneshot,
};

#[path = "support/event_stream.rs"]
mod event_stream;
use event_stream::*;

const AUTH: &str = "local-context-events-test";
const TITLED: &str = "00000000-0000-4000-8000-000000000001";
const UNTITLED: &str = "00000000-0000-4000-8000-000000000002";
const META: &str = "00000000-0000-4000-8000-000000000003";
const MESSAGES: &str = "00000000-0000-4000-8000-000000000004";
const MISSING: &str = "00000000-0000-4000-8000-000000000005";
/// `POST /api/v1/session` 建立的会话。
const LOCAL: &str = "00000000-0000-4000-8000-000000000006";
/// 发出内容块事件的会话。
const PARTS: &str = "00000000-0000-4000-8000-000000000007";
/// 收到助手消息开始事件的会话。
const STARTED: &str = "00000000-0000-4000-8000-000000000008";

/// 事件流在每条带会话的通知上附加的路由字段。它是流按目录过滤事件的依据，
/// 不在 `core-wire` 的定义里。
const ROUTING_FIELDS: [&str; 1] = ["directory"];

/// 哨兵会话的 ID。转录后端只接受 UUID 形状的会话 ID。
fn sentinel_id(index: usize) -> String {
    format!("00000000-0000-4000-8000-{:012x}", 0x100 + index)
}

/// 事件流上的一帧去掉路由字段后，必须能解码成 `core-wire` 为这类事件定义的结构。
fn wire<T: serde::de::DeserializeOwned>(frame: &Value) -> T {
    let mut stripped = frame.clone();
    let Some(properties) = stripped
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    else {
        panic!("the frame has no properties: {frame}");
    };
    for field in ROUTING_FIELDS {
        assert!(
            properties.remove(field).is_some(),
            "the stream adds {field}: {frame}"
        );
    }
    serde_json::from_value(stripped.clone()).unwrap_or_else(|error| {
        panic!(
            "the frame is not the core-wire event {}: {error}\n{stripped}",
            std::any::type_name::<T>()
        )
    })
}

/// 帧上除路由字段以外的字段名，按字典序。
fn payload_fields(frame: &Value) -> Vec<String> {
    let mut fields: Vec<String> = frame["properties"]
        .as_object()
        .expect("properties is an object")
        .keys()
        .filter(|field| !ROUTING_FIELDS.contains(&field.as_str()))
        .cloned()
        .collect();
    fields.sort();
    fields
}

fn session_created(frame: &Value) -> EventSessionCreatedProperties {
    assert_eq!(frame["type"], "session.created");
    let event: EventSessionCreated = wire(frame);
    event.properties
}

fn session_updated(frame: &Value) -> EventSessionUpdatedProperties {
    assert_eq!(frame["type"], "session.updated");
    let event: EventSessionUpdated = wire(frame);
    event.properties
}

/// 按 agent-runtime 的发布方式给业务载荷套上外层：来源和会话标识与运行时发布的一致，
/// 业务载荷在 `properties` 里。
fn runtime_event<P>(
    event_type: &'static str,
    session_id: &str,
    properties: P,
) -> ev::EventEnvelope<P> {
    ev::EventEnvelope::new(
        "evt_stream_test",
        event_type,
        "2026-12-08T00:00:00.000Z",
        properties,
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id)
}

/// Agent 运行时在模型回复开始时发布的领域事件经组合根映射为 `message.created`：助手消息的头，
/// 父消息是该会话最近一条用户消息。整条帧必须能按 `core-wire` 的 `EventMessageCreated` 严格解码，
/// 契约里没有的字段（例如参考实现使用的 `finish: started`）不能出现。
#[tokio::test]
async fn assistant_message_start_reaches_the_stream_as_message_created() {
    let mut running = start().await;
    let session_id = running.register(STARTED, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    // 用户输入先写入会话：它的 `message.created` 让之后的助手消息能认定父消息。
    running
        .probe
        .sessions()
        .api
        .append_message(&session_id, text_message("u1", MessageRole::User), None)
        .await
        .unwrap();
    next_event(&mut running.stream, "message.created").await;
    next_event(&mut running.stream, "message.updated").await;

    running
        .probe
        .emit::<ev::LlmReplyStartedEvent>(runtime_event(
            ev::LlmReplyStartedEvent::NAME,
            STARTED,
            ev::LlmReplyStarted {
                session_id: STARTED.into(),
                run_id: RunId::new("run-1"),
                turn_id: TurnId::from("turn-1"),
                message_id: "a1".into(),
                provider_id: "first".into(),
                model_id: "model-a".into(),
                mode: "plan".into(),
            },
        ));
    let frame = next_event(&mut running.stream, "message.created").await;
    assert_eq!(payload_fields(&frame), ["info", "sessionID"]);
    let properties = message_created(&frame);
    assert_eq!(properties["sessionID"], STARTED);
    let info = &properties["info"];
    assert_eq!(
        info.as_object()
            .map(|info| info.keys().cloned().collect::<Vec<_>>()),
        Some(
            [
                "id",
                "mode",
                "modelID",
                "parentID",
                "providerID",
                "role",
                "sessionID",
                "time",
            ]
            .map(String::from)
            .to_vec()
        ),
        "{info}"
    );
    assert_eq!(info["id"], "a1");
    assert_eq!(info["sessionID"], STARTED);
    assert_eq!(info["role"], "assistant");
    assert_eq!(info["parentID"], "u1");
    assert_eq!(info["providerID"], "first");
    assert_eq!(info["modelID"], "model-a");
    assert_eq!(info["mode"], "plan");
    assert!(
        info["time"]["created"]
            .as_f64()
            .is_some_and(|created| created > 0.0)
    );
    let EventMessageCreatedPropertiesInfo::AssistantMessage(assistant) =
        wire::<EventMessageCreated>(&frame).properties.info
    else {
        panic!("the frame decodes as an assistant message");
    };
    assert_eq!(assistant.id, "a1");
    assert_eq!(assistant.role, AssistantMessageRole::Assistant);
    assert_eq!(assistant.parent_id.as_deref(), Some("u1"));
    assert_eq!(assistant.model_id.as_deref(), Some("model-a"));
    assert!(assistant.finish.is_none());

    // 没有完成的尝试按认定它的消息标识发 `message.updated`，`finish` 为 `failed` 并带失败原因；
    // 帧同样必须能按 `core-wire` 严格解码。
    running
        .probe
        .emit::<ev::LlmReplyCompletedEvent>(runtime_event(
            ev::LlmReplyCompletedEvent::NAME,
            STARTED,
            ev::LlmReplyCompleted {
                session_id: STARTED.into(),
                run_id: RunId::new("run-1"),
                turn_id: TurnId::from("turn-1"),
                message_id: "a2".into(),
                provider_id: String::new(),
                model_id: String::new(),
                mode: String::new(),
                created_at_ms: 1_700_000_000_000,
                outcome: ev::LlmReplyOutcome::Failed {
                    error: "model stream ended without a result".into(),
                },
            },
        ));
    let frame = next_event(&mut running.stream, "message.updated").await;
    assert_eq!(payload_fields(&frame), ["info", "sessionID"]);
    let EventMessageUpdatedPropertiesInfo::AssistantMessage(failed) =
        wire::<EventMessageUpdated>(&frame).properties.info
    else {
        panic!("the frame decodes as an assistant message");
    };
    assert_eq!(failed.id, "a2");
    assert_eq!(failed.time.created, 1_700_000_000_000.0);
    assert!(failed.time.completed.is_some());
    assert_eq!(
        failed.finish,
        Some(core_wire::events::message::AssistantMessageFinish::Failed)
    );
    assert_eq!(
        failed.error.map(|error| error.message),
        Some("model stream ended without a result".into())
    );
    assert_eq!(failed.parent_id.as_deref(), Some("u1"));

    // 运行时没有给出模式时使用默认模式。
    running
        .probe
        .emit::<ev::LlmReplyStartedEvent>(runtime_event(
            ev::LlmReplyStartedEvent::NAME,
            STARTED,
            ev::LlmReplyStarted {
                session_id: STARTED.into(),
                run_id: RunId::new("run-1"),
                turn_id: TurnId::from("turn-1"),
                message_id: "a2".into(),
                provider_id: String::new(),
                model_id: String::new(),
                mode: String::new(),
            },
        ));
    let frame = next_event(&mut running.stream, "message.created").await;
    let info = &message_created(&frame)["info"];
    assert_eq!(info["mode"], "normal");
    assert_eq!(info["providerID"], "");
    assert_eq!(info["modelID"], "");

    running.stop().await;
}

/// `message.created` 的 `properties`。
///
/// 消息载荷目前是本地的 `{ type, message }` 结构（见 `context_events::message_info`），不是
/// `core-wire` 的 `UserMessage`/`AssistantMessage`：这是已知偏差，所以这里不做 core-wire 解码，
/// 只断言实际发出的字段。
fn message_created(frame: &Value) -> Value {
    assert_eq!(frame["type"], "message.created");
    frame["properties"].clone()
}

/// 测试数据仍用 wire 内容块描述；发布前转成领域内容块。
fn domain_block(part: &Part) -> ev::LlmBlock {
    use core_wire::events::message::Part;
    let (part_id, message_id, content, started_at_ms, ended_at_ms) = match part {
        Part::TextPart(text) => (
            text.id.clone(),
            text.message_id.clone(),
            ev::LlmBlockContent::Text {
                text: text.text.clone(),
            },
            text.time.as_ref().map_or(0, |time| time.start as u64),
            text.time
                .as_ref()
                .and_then(|time| time.end.map(|end| end as u64)),
        ),
        Part::ReasoningPart(reasoning) => (
            reasoning.id.clone(),
            reasoning.message_id.clone(),
            ev::LlmBlockContent::Reasoning {
                text: reasoning.text.clone(),
                signature: reasoning
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("signature"))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned),
            },
            reasoning.time.start as u64,
            reasoning.time.end.map(|end| end as u64),
        ),
        Part::ToolPart(tool) => (
            tool.id.clone(),
            tool.message_id.clone(),
            ev::LlmBlockContent::Tool {
                call_id: tool.call_id.clone(),
                tool: tool.tool.clone(),
                input: tool_json_input(&tool.state),
            },
            tool_start_ms(&tool.state),
            None,
        ),
        // 领域内容块只有这三种；其余 wire 内容块不是模型回复的产物。
        other => panic!("no domain block for {other:?}"),
    };
    ev::LlmBlock {
        message_id,
        part_id,
        started_at_ms,
        ended_at_ms,
        content,
    }
}

/// 工具块各种状态里的入参，转回 JSON 对象。
fn tool_json_input(state: &core_wire::events::message::ToolState) -> serde_json::Value {
    use core_wire::events::message::ToolState;
    let input = match state {
        ToolState::Running(state) => state.input.clone(),
        ToolState::Completed(state) => state.input.clone(),
        ToolState::Error(state) => state.input.clone(),
        ToolState::Pending(state) => state.input.clone(),
        ToolState::Stalled(state) => state.input.clone(),
    };
    serde_json::to_value(input).unwrap_or_default()
}

/// 工具块各种状态里的开始时间。
fn tool_start_ms(state: &core_wire::events::message::ToolState) -> u64 {
    use core_wire::events::message::ToolState;
    let start = match state {
        ToolState::Running(state) => state.time.start,
        ToolState::Completed(state) => state.time.start,
        ToolState::Error(state) => state.time.start,
        ToolState::Stalled(state) => state.time.start,
        // 等待中的调用还没有开始时刻。
        ToolState::Pending(_) => 0.0,
    };
    start as u64
}

/// `message.removed` 的 `properties`；为何不解码成 core-wire 事件见 [`message_created`]。
fn message_removed(frame: &Value) -> Value {
    assert_eq!(frame["type"], "message.removed");
    frame["properties"].clone()
}

fn message_part_updated(frame: &Value) -> EventMessagePartUpdatedProperties {
    assert_eq!(frame["type"], "message.part.updated");
    let event: EventMessagePartUpdated = wire(frame);
    event.properties
}

fn message_part_delta(frame: &Value) -> EventMessagePartDeltaProperties {
    assert_eq!(frame["type"], "message.part.delta");
    let event: EventMessagePartDelta = wire(frame);
    event.properties
}

/// 保存探针插件拿到的运行上下文；服务在用到时再解析。依赖按可选方式声明：
/// 插件不因某个服务尚未发布而停在等待状态，解析失败时错误会指出缺少的是哪个服务。
#[derive(Default)]
struct Probe(Mutex<Option<PluginRunContext>>);

/// 测试专用的 Cordis 插件：装配时把运行上下文交给测试。
struct ProbePlugin;

impl Plugin for ProbePlugin {
    type Config = Arc<Probe>;
    type Input = Arc<Probe>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.context-events-probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<SessionService>()
            .optional::<SessionMetaService>()
            .optional::<SessionMetaTitleService>()
            .optional::<SseEventBusService>()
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
    fn service<S: Service>(&self) -> Arc<S> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .expect("the probe plugin is active")
            .service_snapshot::<S>()
            .map_err(io::Error::other)
            .expect("the service is published")
    }

    fn sessions(&self) -> Arc<SessionService> {
        self.service()
    }

    fn meta(&self) -> Arc<SessionMetaService> {
        self.service()
    }

    fn bus(&self) -> Arc<SseEventBusService> {
        self.service()
    }

    /// 在服务的 Cordis 上下文上发布一个领域事件。
    fn emit<E: Event>(&self, payload: E::Args) {
        let context = self
            .0
            .lock()
            .unwrap()
            .as_ref()
            .expect("the probe plugin is active")
            .context()
            .clone();
        context.emit::<E>(payload).expect("the event is dispatched");
    }
}

/// 一个正在运行、已打开事件流的服务。
struct Running {
    directory: Arc<tempfile::TempDir>,
    probe: Arc<Probe>,
    stream: BufReader<TcpStream>,
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<io::Result<()>>,
    sentinels: usize,
}

async fn start() -> Running {
    let directory = Arc::new(tempfile::tempdir().unwrap());
    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.context-events-probe"),
            ProbePlugin,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
    let state = handle.settle().await.unwrap().state;
    assert_eq!(state, FiberState::Active, "the probe plugin did not start");
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let address = service.local_addr().unwrap();
    let server = tokio::spawn(service.serve_with_model_catalog(catalog(), gateway, async {
        let _ = stopped.await;
    }));
    // 先打开事件流，再触发会话操作。
    let stream = open_stream(address, AUTH).await;
    Running {
        directory,
        probe,
        stream,
        address,
        stop: Some(stop),
        server,
        sentinels: 0,
    }
}

/// 发送一条带鉴权的 HTTP 请求，返回状态码与 JSON 响应体；与客户端一样走真实的端点。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    tokio::time::timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let headers = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let message = format!("{headers}{body}");
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

impl Running {
    /// 通过会话服务建立会话，走的是 HTTP 接口使用的同一条路径；`params` 是创建请求的参数。
    async fn register(&self, session_id: &str, params: &[(&str, Value)]) -> SessionId {
        let session_id = SessionId::from(session_id);
        self.probe
            .sessions()
            .api
            .create_session(CreateSessionParams {
                session_id: Some(session_id.clone()),
                cwd: Some(self.directory.path().to_path_buf()),
                params: params
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), value.clone()))
                    .collect(),
                ..Default::default()
            })
            .await
            .unwrap();
        session_id
    }

    /// 用哨兵会话的建立通知界定事件窗口：返回哨兵之前读到的事件。
    async fn window(&mut self) -> Vec<(String, Value)> {
        self.sentinels += 1;
        let sentinel = sentinel_id(self.sentinels);
        self.register(&sentinel, &[]).await;
        let (body, before) = event_stream::events_until(&mut self.stream, "session.created").await;
        assert_eq!(body["properties"]["sessionID"], sentinel);
        before
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        tokio::time::timeout(DEADLINE, self.server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    fn cwd(&self) -> PathBuf {
        self.directory.path().to_path_buf()
    }
}

/// 只有建立会话才产生对外的 `session.created`：载荷是 `core-wire` 定义的会话事件，标题取
/// 创建请求里的 `title`，没有给出时是默认标题。恢复已有会话不产生 `session.created`，但会话
/// 之后的事件照常到达事件流。
#[tokio::test]
async fn session_created_is_only_emitted_when_a_session_is_created() {
    let mut running = start().await;

    // 创建请求里带有 title：通知的载荷只有 core-wire 定义的两个字段，标题就是这个 title。
    let titled = running
        .register(TITLED, &[("title", json!("Fix login"))])
        .await;
    let frame = next_event(&mut running.stream, "session.created").await;
    let properties = session_created(&frame);
    assert_eq!(properties.session_id, TITLED);
    assert_eq!(payload_fields(&frame), ["info", "sessionID"]);
    let info = properties.info;
    assert_eq!(info.id, TITLED);
    assert_eq!(info.title, "Fix login");
    assert_eq!(info.project_id, "default");
    assert_eq!(info.slug, TITLED, "the slug is the session id");
    assert!(info.time.created > 0.0);

    // 标题插件把创建请求里的 title 写进会话元数据，随后到达的 `session.updated` 带同一个
    // 标题。登记时其他插件也可能写入初始元数据，读到这个标题为止。
    loop {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = session_updated(&frame);
        assert_eq!(properties.session_id, TITLED);
        if properties.info.title == "Fix login" {
            break;
        }
    }

    // 创建请求没有给出 title：默认标题。
    running.register(UNTITLED, &[]).await;
    let frame = next_event(&mut running.stream, "session.created").await;
    let properties = session_created(&frame);
    assert_eq!(properties.session_id, UNTITLED);
    assert_eq!(properties.info.title, "(session)");

    // 关闭后重新打开是一次恢复：不产生 session.created。关闭的对外名是 `session.deleted`
    // （`session/next/closed` 的映射结果）。
    let sessions = running.probe.sessions();
    sessions.api.close_session(&titled).await.unwrap();
    next_event(&mut running.stream, "session.deleted").await;
    sessions.api.open_session(&titled, None).await.unwrap();
    let before = running.window().await;
    assert!(before.iter().all(|(name, _)| name != "session.created"));

    // 恢复之后会话的事件照常到达：通过标题插件修改标题，通知带新的标题和会话的工作目录。
    rename(&running.probe, TITLED, "Renamed").await;
    loop {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = session_updated(&frame);
        assert_eq!(properties.session_id, TITLED);
        if properties.info.title == "Renamed" {
            assert_eq!(
                properties.info.directory,
                running.cwd().to_string_lossy().as_ref()
            );
            break;
        }
    }
    running.stop().await;
}

/// 会话没有路由信息的领域事件被丢弃，事件流不受影响；总线把它计入被过滤的映射，而不是
/// 上下文无效。
#[tokio::test]
async fn event_without_routing_is_dropped() {
    let mut running = start().await;
    let bus = running.probe.bus();
    let before = bus.observation();
    running
        .probe
        .emit::<SessionClosedEvent>(SessionClosedPayload {
            session_id: SessionId::from(MISSING),
        });
    let seen = running.window().await;
    assert!(
        seen.iter().all(|(name, _)| name != "session.deleted"),
        "{seen:?}"
    );
    let after = bus.observation();
    assert_eq!(
        after.mapping_dropped_filtered,
        before.mapping_dropped_filtered + 1
    );
    assert_eq!(
        after.mapping_dropped_invalid_context, before.mapping_dropped_invalid_context,
        "a session without routing is not a context failure of the bus"
    );
    running.stop().await;
}

#[tokio::test]
async fn compact_events_carry_the_compaction_boundary_payload() {
    let mut running = start().await;
    running.register(MESSAGES, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    running
        .probe
        .emit::<SessionCompactedEvent>(SessionCompacted {
            session_id: SessionId::from(MESSAGES),
            operation_id: "op-1".to_owned(),
            revision: MessageRevision {
                revision_id: "7".to_owned(),
            },
            trigger: CompactTrigger::Manual,
        });
    let frame = next_event(&mut running.stream, "session.compacted").await;
    // core-wire 的 `session.compacted` 只有 sessionID 与可选统计项（deny_unknown_fields）。
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    assert_eq!(frame["properties"]["trigger"], "manual");
    assert!(frame["properties"]["operationId"].is_null(), "{frame}");

    running.probe.emit::<CompactBoundaryEvent>(CompactBoundary {
        session_id: SessionId::from(MESSAGES),
        operation_id: "op-1".to_owned(),
        trigger: CompactTrigger::Manual,
        pre_tokens: 1200,
        messages_summarized: 7,
        preserved_segment: true,
    });
    let frame = next_event(&mut running.stream, "compact_boundary").await;
    // `compact_boundary` 不在 core-wire 里，按约定的固定格式发。
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    assert_eq!(frame["properties"]["trigger"], "manual");
    assert_eq!(frame["properties"]["preTokens"], 1200_i32);
    assert_eq!(frame["properties"]["messageSummarized"], 7_i32);
    assert_eq!(frame["properties"]["preservedSegment"], true);

    running.stop().await;
}

/// 回退完成与文件历史更新经公共事件桥接进入 SSE：`session.reverted` 带目标消息，
/// `file_history.updated` 带会话 ID。
#[tokio::test]
async fn revert_and_file_history_events_reach_the_stream() {
    let mut running = start().await;
    running.register(MESSAGES, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    running
        .probe
        .emit::<SessionRevertedEvent>(SessionRevertedPayload {
            session_id: SessionId::from(MESSAGES),
            message_id: MessageId("m-1".to_owned()),
            part_id: None,
            snapshot: None,
        });
    let frame = next_event(&mut running.stream, "session.reverted").await;
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    assert_eq!(frame["properties"]["messageID"], "m-1");
    let typed: core_wire::events::session::EventSessionReverted =
        serde_json::from_value(frame.clone()).expect("session.reverted matches core-wire");
    assert_eq!(typed.properties.session_id, MESSAGES);
    assert_eq!(typed.properties.message_id.as_deref(), Some("m-1"));

    running
        .probe
        .emit::<FileHistoryUpdatedEvent>(FileHistoryUpdatedPayload {
            session_id: SessionId::from(MESSAGES),
        });
    let frame = next_event(&mut running.stream, "file_history.updated").await;
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    let typed: core_wire::events::file_history::EventFileHistoryUpdated =
        serde_json::from_value(frame.clone()).expect("file_history.updated matches core-wire");
    assert_eq!(typed.properties.session_id, MESSAGES);

    running.stop().await;
}

/// 压缩三事件必须能按 core-wire 的结构解码（`deny_unknown_fields`），
/// 也就是字段名、必填项与可选性都对齐契约。
#[tokio::test]
async fn compaction_events_decode_as_core_wire_payloads() {
    let mut running = start().await;
    running.register(MESSAGES, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    running
        .probe
        .emit::<CompactionStartedEvent>(CompactionStarted {
            session_id: SessionId::from(MESSAGES),
            operation_id: "op-1".to_owned(),
            trigger: CompactTrigger::Manual,
        });
    let frame = next_event(&mut running.stream, "session.next.compaction.started").await;
    let started: EventSessionNextCompactionStarted = wire(&frame);
    assert_eq!(started.properties.session_id, MESSAGES);
    assert_eq!(started.properties.message_id, "compact-summary-op-1");
    assert_eq!(
        started.properties.reason,
        EventSessionNextCompactionStartedPropertiesReason::Manual
    );

    running.probe.emit::<CompactionEndedEvent>(CompactionEnded {
        session_id: SessionId::from(MESSAGES),
        operation_id: "op-1".to_owned(),
        message_id: None,
        reason: CompactionEndReason::Auto,
        trigger: CompactTrigger::Manual,
        recent: Some("- traced the last request".to_owned()),
        error: None,
        pre_tokens: Some(1000),
        post_tokens: Some(200),
        summary_text: Some(
            "1. Primary Request\n12. Recent Interaction Trace:\n- traced".to_owned(),
        ),
    });
    let frame = next_event(&mut running.stream, "session.next.compaction.ended").await;
    let ended: EventSessionNextCompactionEnded = wire(&frame);
    assert_eq!(
        ended.properties.reason,
        EventSessionNextCompactionEndedPropertiesReason::Manual,
        "手动压缩的 reason 必须是 manual"
    );
    assert_eq!(ended.properties.recent, "- traced the last request");
    assert_eq!(ended.properties.pre_tokens, Some(1000.0_f64));
    assert_eq!(ended.properties.post_tokens, Some(200.0_f64));
    assert_eq!(
        ended.properties.summary_text.as_deref(),
        Some("1. Primary Request\n12. Recent Interaction Trace:\n- traced")
    );

    running
        .probe
        .emit::<SessionCompactedEvent>(SessionCompacted {
            session_id: SessionId::from(MESSAGES),
            operation_id: "op-1".to_owned(),
            revision: MessageRevision {
                revision_id: "7".to_owned(),
            },
            trigger: CompactTrigger::Manual,
        });
    let frame = next_event(&mut running.stream, "session.compacted").await;
    let compacted: EventSessionCompacted = wire(&frame);
    assert_eq!(compacted.properties.session_id, MESSAGES);
    assert_eq!(compacted.properties.trigger.as_deref(), Some("manual"));

    running.stop().await;
}

/// Agent 运行时发布的模型回复内容块领域事件经组合根映射为 SSE 通知：`message.part.updated` 带
/// 内容块的完整快照，`message.part.delta` 带文本增量。两者随广播分发，到达未声明目录过滤的
/// 实例级事件流；帧去掉路由字段（`directory`）后必须能解码成 `core-wire` 为这两类事件定义
/// 的结构。测试数据仍按 wire 内容块描述，发布前用 [`domain_block`] 转成领域内容块。
#[tokio::test]
async fn message_part_events_reach_the_event_stream() {
    let mut running = start().await;
    running.register(PARTS, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    running
        .probe
        .emit::<ev::LlmBlockReceivedEvent>(runtime_event(
            ev::LlmBlockReceivedEvent::NAME,
            PARTS,
            ev::LlmBlockReceived {
                session_id: PARTS.into(),
                run_id: RunId::new("run-1"),
                turn_id: TurnId::from("turn-1"),
                block: domain_block(&Part::TextPart(TextPart {
                    id: "prt_0".into(),
                    session_id: PARTS.into(),
                    message_id: "m1".into(),
                    field_type: TextPartType::Text,
                    text: "hello".into(),
                    synthetic: None,
                    ignored: None,
                    time: Some(TextPartTime {
                        start: 1.0,
                        end: Some(2.0),
                    }),
                    metadata: None,
                })),
            },
        ));
    let frame = next_event(&mut running.stream, "message.part.updated").await;
    let properties = message_part_updated(&frame);
    assert_eq!(properties.session_id, PARTS);
    let Part::TextPart(part) = properties.part else {
        panic!("the frame carries a core-wire text part");
    };
    assert_eq!(part.id, "prt_0");
    assert_eq!(part.message_id, "m1");
    assert_eq!(part.text, "hello");
    assert_eq!(
        part.time.map(|time| (time.start, time.end)),
        Some((1.0, Some(2.0)))
    );

    running
        .probe
        .emit::<ev::LlmChunkReceivedEvent>(runtime_event(
            ev::LlmChunkReceivedEvent::NAME,
            PARTS,
            ev::LlmChunkReceived {
                session_id: PARTS.into(),
                run_id: RunId::new("run-1"),
                turn_id: TurnId::from("turn-1"),
                message_id: "m1".into(),
                part_id: "prt_0".into(),
                field: ev::LlmChunkField::Text,
                chunk: "hello".into(),
            },
        ));
    let frame = next_event(&mut running.stream, "message.part.delta").await;
    let properties = message_part_delta(&frame);
    assert_eq!(properties.session_id, PARTS);
    assert_eq!(properties.message_id, "m1");
    assert_eq!(properties.part_id, "prt_0");
    assert_eq!(properties.field, "text");
    assert_eq!(properties.delta, "hello");

    // 增量按序累积：第二条增量到达同一条流，内容与顺序都保持原样。
    running
        .probe
        .emit::<ev::LlmChunkReceivedEvent>(runtime_event(
            ev::LlmChunkReceivedEvent::NAME,
            PARTS,
            ev::LlmChunkReceived {
                session_id: PARTS.into(),
                run_id: RunId::new("run-1"),
                turn_id: TurnId::from("turn-1"),
                message_id: "m1".into(),
                part_id: "prt_0".into(),
                field: ev::LlmChunkField::Text,
                chunk: "!".into(),
            },
        ));
    let frame = next_event(&mut running.stream, "message.part.delta").await;
    assert_eq!(message_part_delta(&frame).delta, "!");
    running.stop().await;
}

/// 每次元数据写入各产生一条 `session.updated`：不做时间窗合并，短时间内的连续变更一条不少，
/// 每条都带本次写入的键与值（通知带的是变更，不是最终态）。
#[tokio::test]
async fn every_metadata_write_produces_its_own_session_updated() {
    let mut running = start().await;
    running.register(META, &[]).await;
    next_event(&mut running.stream, "session.created").await;
    for title in ["v1", "v2", "v3"] {
        set_title(&running.probe, META, title).await;
    }

    // 会话登记后标题插件可能补写初始元数据，那些通知的标题不在本次写入之列，不参与比较。
    let mut seen_titles = Vec::new();
    while seen_titles.len() < 3 {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = session_updated(&frame);
        assert_eq!(properties.session_id, META);
        let title = properties
            .info
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("custom_title"))
            .and_then(Value::as_str)
            .filter(|title| ["v1", "v2", "v3"].contains(title))
            .map(str::to_owned);
        if let Some(title) = title {
            seen_titles.push(title);
        }
    }
    assert_eq!(seen_titles, ["v1", "v2", "v3"]);

    // 三次写入就是三帧：没有窗口末补发的尾帧。
    let seen = running.window().await;
    assert!(
        seen.iter().all(|(name, _)| name != "session.updated"),
        "{seen:?}"
    );
    running.stop().await;
}

/// `session.updated` 带上本次变更的元数据：已知键同时映射到 `core-wire` 已有的顶层字段，
/// 没有对应字段的键只留在 `metadata` 里。`session.created` 没有变更可带。
#[tokio::test]
async fn session_updated_carries_the_changed_metadata() {
    let mut running = start().await;
    running.register(META, &[]).await;
    let frame = next_event(&mut running.stream, "session.created").await;
    let created = session_created(&frame);
    assert!(
        created.info.metadata.is_none(),
        "session.created 不带变更：{}",
        created.info.metadata.as_ref().map_or_else(
            || "metadata 为 None".to_owned(),
            |metadata| format!("metadata={metadata:?}")
        )
    );

    set_meta(
        &running.probe,
        META,
        "codeagent.permission",
        "permission_mode",
        json!("plan"),
    )
    .await;

    loop {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = session_updated(&frame);
        let changed = properties
            .info
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("permission_mode"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if changed.as_deref() != Some("plan") {
            continue;
        }
        assert_eq!(
            properties.info.permission_mode,
            Some(PermissionModeInput::Plan),
            "已知键同时映射到顶层字段"
        );
        break;
    }
    running.stop().await;
}

/// 追加 user 或 assistant 消息各产生一条 `message.created`，并带上消息本身；删除区间和回退为
/// 每条被移除的消息产生一条 `message.removed`；system 角色的消息不产生 `message.created`；
/// 关闭会话产生 `session.deleted`（`session/next/closed` 的对外名），它只带会话 ID。
#[tokio::test]
async fn message_and_close_events_carry_the_expected_payloads() {
    let mut running = start().await;
    let session_id = running.register(MESSAGES, &[]).await;
    next_event(&mut running.stream, "session.created").await;
    let sessions = running.probe.sessions();
    let sessions = &sessions.api;

    for id in ["m1", "m2", "m3"] {
        sessions
            .append_message(&session_id, text_message(id, MessageRole::User), None)
            .await
            .unwrap();
    }
    for id in ["m1", "m2", "m3"] {
        let frame = next_event(&mut running.stream, "message.created").await;
        let properties = message_created(&frame);
        assert_eq!(payload_fields(&frame), ["info", "sessionID"]);
        assert_eq!(properties["sessionID"], MESSAGES);
        let info = &properties["info"];
        assert_eq!(info["id"], id);
        assert_eq!(info["role"], "user");
        assert_eq!(info["sessionID"], MESSAGES);
    }

    // assistant 消息同样进视图：角色与结束原因随消息带出。本地载荷不带 token 用量（已知偏差）。
    let mut reply = text_message("a1", MessageRole::Assistant);
    reply.usage = Some(NormalizedTokenUsage {
        input_tokens: 12,
        output_tokens: 3,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 4,
    });
    reply.stop_reason = Some("end_turn".into());
    sessions
        .append_message(&session_id, reply, None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.created").await;
    let properties = message_created(&frame);
    let info = &properties["info"];
    assert_eq!(info["id"], "a1");
    assert_eq!(info["role"], "assistant");

    // API 出错的 assistant 消息同样产生一条通知；错误信息不在本地载荷里（已知偏差）。
    let mut failed = text_message("a2", MessageRole::Assistant);
    failed.is_api_error = true;
    sessions
        .append_message(&session_id, failed, None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.created").await;
    let properties = message_created(&frame);
    let info = &properties["info"];
    assert_eq!(info["id"], "a2");
    assert_eq!(info["role"], "assistant");

    // 工具结果在转录里按 user 消息保存，对外带 `tool` 角色。
    sessions
        .append_message(&session_id, text_message("t1", MessageRole::Tool), None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.created").await;
    let properties = message_created(&frame);
    assert_eq!(properties["info"]["role"], "user");
    assert_eq!(properties["info"]["id"], "t1");

    // system 角色的消息在 core-wire 里没有对应的类型：不产生 message.created。
    sessions
        .append_message(&session_id, text_message("s1", MessageRole::System), None)
        .await
        .unwrap();
    let seen = running.window().await;
    assert!(
        seen.iter().all(|(name, _)| name != "message.created"),
        "{seen:?}"
    );

    sessions
        .delete_message(
            &session_id,
            MessageRange {
                start: MessageId("m2".into()),
                end: MessageId("m3".into()),
            },
            None,
        )
        .await
        .unwrap();
    for id in ["m2", "m3"] {
        let frame = next_event(&mut running.stream, "message.removed").await;
        let properties = message_removed(&frame);
        assert_eq!(payload_fields(&frame), ["info", "messageID", "sessionID"]);
        assert_eq!(properties["sessionID"], MESSAGES);
        assert_eq!(properties["messageID"], id);
        assert_eq!(properties["info"]["id"], id);
    }

    sessions
        .rewind_message(&session_id, MessageId("m1".into()), None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.removed").await;
    assert_eq!(message_removed(&frame)["messageID"], "m1");

    sessions.close_session(&session_id).await.unwrap();
    let frame = next_event(&mut running.stream, "session.deleted").await;
    // 关闭映射为对外的 session.deleted；它只带会话 ID。
    assert_eq!(payload_fields(&frame), ["sessionID"]);
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    running.stop().await;
}

/// `POST /api/v1/session` 建立的会话，它的会话与消息事件到达事件流：建立时是一次
/// `session.created`，之后标题变更、追加消息和关闭各有对应的事件。事件带会话的工作目录，
/// 事件流按目录过滤。
#[tokio::test]
async fn events_reach_the_stream_for_sessions_registered_by_the_session_service() {
    let mut running = start().await;
    let session_id = running.register(LOCAL, &[]).await;
    let sessions = running.probe.sessions();

    // 建立即产生 `session.created`，带会话的工作目录和默认标题。
    let frame = next_event(&mut running.stream, "session.created").await;
    let properties = session_created(&frame);
    assert_eq!(properties.session_id, LOCAL);
    let created = properties.info;
    assert_eq!(created.id, LOCAL);
    assert_eq!(created.directory, running.cwd().to_string_lossy().as_ref());
    assert_eq!(created.title, "(session)");
    assert!(created.time.created > 0.0);

    // 标题变更产生 `session.updated`，带变更后的标题和同一个工作目录。建立后标题插件可能
    // 补写初始元数据，读到本次写入的标题为止。
    set_title(&running.probe, LOCAL, "Local title").await;
    loop {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = session_updated(&frame);
        assert_eq!(properties.session_id, LOCAL);
        if properties.info.title == "Local title" {
            assert_eq!(properties.info.directory, created.directory);
            assert!(properties.info.time.created > 0.0);
            break;
        }
    }

    // 追加消息产生 `message.created`。
    sessions
        .api
        .append_message(&session_id, text_message("l1", MessageRole::User), None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.created").await;
    assert_eq!(message_created(&frame)["sessionID"], LOCAL);

    // 关闭产生 `session.deleted`（`session/next/closed` 的对外名）。重新打开是一次恢复：不产生
    // `session.created`，但会话之后的事件照常到达。
    sessions.api.close_session(&session_id).await.unwrap();
    let frame = next_event(&mut running.stream, "session.deleted").await;
    assert_eq!(frame["properties"]["sessionID"], LOCAL);
    sessions.api.open_session(&session_id, None).await.unwrap();
    let seen = running.window().await;
    assert!(
        seen.iter().all(|(name, _)| name != "session.created"),
        "{seen:?}"
    );
    sessions
        .api
        .append_message(&session_id, text_message("l2", MessageRole::User), None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.created").await;
    assert_eq!(message_created(&frame)["sessionID"], LOCAL);
    running.stop().await;
}

/// 删除会话成功后在事件流上留下两条通知：关闭（`session/next/closed`）映射的
/// `session.deleted`，以及删除（`session/next/deleted`）映射的 `session.next.deleted`。
/// 只登记到会话服务的会话没有存储层登记，删除通知仍要用关闭前记下的路由。
#[tokio::test]
async fn deleting_a_session_reaches_the_stream_as_session_next_deleted() {
    let mut running = start().await;
    running.register(LOCAL, &[]).await;
    // 登记先产生 `session.created`，确保会话已经登记；删除通知要用这条登记解算路由。
    next_event(&mut running.stream, "session.created").await;

    let (status, body) = request(
        running.address,
        "DELETE",
        &format!("/api/v1/session/{LOCAL}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, Value::Bool(true), "{body}");

    // 删除先关闭会话：对外沿用 `session.deleted`。
    let frame = next_event(&mut running.stream, "session.deleted").await;
    assert_eq!(frame["properties"]["sessionID"], LOCAL);
    // 删除生效后发出新增的 `session.next.deleted`，同样只带会话 ID。
    let frame = next_event(&mut running.stream, "session.next.deleted").await;
    assert_eq!(payload_fields(&frame), ["sessionID"]);
    assert_eq!(frame["properties"]["sessionID"], LOCAL);
    running.stop().await;
}

/// 现在发出的 `message.created` 载荷是嵌套的 `{ type, message }`，内容块按转录的形状展开。
///
/// TUI 的 `decode_sdk_message` 正是按这几个字段解析：`info.message.role == "assistant"`、
/// 非空 `message.id`、思考块取 `block["thinking"]`、正文取 `block["text"]`。这里把实际发出
/// 的帧钉住，避免形状再漂移。
#[tokio::test]
async fn message_created_carries_the_nested_message_the_tui_decodes() {
    let mut running = start().await;
    let session_id = running.register(MESSAGES, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    let reply = Message {
        role: MessageRole::Assistant,
        content: vec![
            MessageBlock::Thinking("先看文件".into()),
            MessageBlock::Text("看完了".into()),
        ],
        ..text_message("reply-1", MessageRole::Assistant)
    };
    running
        .probe
        .sessions()
        .api
        .append_message(&session_id, reply, None)
        .await
        .unwrap();

    let frame = next_event(&mut running.stream, "message.created").await;
    println!("{frame}");
    let properties = &frame["properties"];
    assert_eq!(properties["sessionID"], MESSAGES);
    let info = &properties["info"];
    // SDK 形状：`message.created` 只带消息头，正文由 `message.updated` 带出。
    assert_eq!(info["role"], "assistant");
    assert_eq!(info["id"], "reply-1");
    running.stop().await;
}

/// 上下文用量经 core-wire 的 `session.updated` 通知发出：`info` 只带会话 ID 与 `tokens`，
/// 路由字段与其它会话通知一致。
#[tokio::test]
async fn context_usage_reaches_the_stream_as_session_updated() {
    let mut running = start().await;
    let session_id = running.register(LOCAL, &[]).await;
    next_event(&mut running.stream, "session.created").await;

    running.probe.emit::<ContextUsageEvent>(ContextUsage {
        session_id,
        input_usage: 12,
        output_usage: 3,
        cache_usage: 9,
        estimate_total_usage: 21,
    });

    // 建立会话后标题插件可能先发 `session.updated`；读到带 tokens 的那一条为止。
    loop {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = &frame["properties"];
        let Some(tokens) = properties["info"]["tokens"].as_object() else {
            continue;
        };
        assert_eq!(payload_fields(&frame), ["info", "sessionID"]);
        assert_eq!(properties["sessionID"], LOCAL);
        assert_eq!(
            properties["directory"],
            running.cwd().to_string_lossy().as_ref()
        );
        assert_eq!(properties["info"]["id"], LOCAL);
        let info = properties["info"].as_object().expect("info is an object");
        let keys: Vec<&str> = info.keys().map(String::as_str).collect();
        assert_eq!(keys, ["id", "tokens"]);
        assert_eq!(tokens["input"], 12.0_f64);
        assert_eq!(tokens["output"], 3.0_f64);
        assert_eq!(tokens["cache"]["read"], 9.0_f64);
        assert_eq!(tokens["contextWindow"], 21.0_f64);
        break;
    }
    running.stop().await;
}

fn text_message(id: &str, role: MessageRole) -> Message {
    Message {
        id: MessageId(id.into()),
        uuid: String::new(),
        role,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(format!("message {id}"))],
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: Default::default(),
    }
}

/// 写入会话的自定义标题；每次写入都会触发一次 `session.updated`。
async fn set_title(probe: &Probe, session_id: &str, title: &str) {
    set_meta(
        probe,
        session_id,
        "context-events-probe",
        "custom_title",
        json!(title),
    )
    .await;
}

/// 写入一项会话元数据；每次生效的写入都会触发一次 `session.updated`。
async fn set_meta(probe: &Probe, session_id: &str, plugin_name: &str, name: &str, value: Value) {
    probe
        .meta()
        .api
        .set_session_meta(SetSessionMetaParams {
            session_id: SessionId::from(session_id),
            plugin_name: plugin_name.into(),
            name: name.into(),
            value,
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();
}

/// 通过标题插件修改会话的自定义标题：与创建时写入标题的是同一个插件，因此覆盖的是同一个
/// 字段。用别的插件名写同名字段会留下两个标题，显示时取到哪一个是不确定的。
async fn rename(probe: &Probe, session_id: &str, title: &str) {
    probe
        .service::<SessionMetaTitleService>()
        .api
        .save_custom_title(&SessionId::from(session_id), title, TitleSource::User, None)
        .await
        .unwrap();
}

/// 服务启动需要的最小模型目录；这里不发起模型请求。
fn catalog() -> CatalogConfig<LoopbackModelProvider> {
    let route =
        LoopbackModelProvider::new("127.0.0.1:9".parse().unwrap(), "model-a", Some("key-a"))
            .unwrap()
            .with_dispatch_fingerprint(None);
    CatalogConfig {
        default: ModelRef {
            provider_id: "first".into(),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    }
}
