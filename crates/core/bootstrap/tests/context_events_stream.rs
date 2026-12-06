//! 通过真实的 HTTP 事件流做黑盒验证：会话与消息的领域事件经组合根映射为 SSE 通知，帧上的
//! 载荷必须符合 `core-wire` 为对应事件定义的结构。
//!
//! 测试挂一个探针插件取得存储服务、`SessionService`、`SessionMetaService`、事件总线和 Cordis
//! 上下文，用它们触发真实的会话操作或直接发布领域事件，再像客户端一样从 `GET /api/v1/event`
//! 读取帧。每一帧去掉事件流附加的两个路由字段（`directory`、`ownerID`）后，都必须能解码成
//! `core-wire` 为这类事件定义的结构。
//! 会话由会话插件建立（`POST /api/v1/session` 走的同一条路径）：只有建立会话才产生对外的
//! `session.created`，恢复已有会话不产生，但会话之后的事件照常到达事件流。
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionMetaService, SessionMetaTitleService, SessionService,
};
use context_management_contracts::session::session_meta::SetSessionMetaParams;
use context_management_contracts::session::session_meta_title::TitleSource;
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageBlock, MessageId, MessageKind, MessageRange,
    MessageRevision, MessageRole, SessionClosedPayload,
};
use context_management_contracts::session_management::compact::{
    CompactBoundary, CompactTrigger, CompactionDelta, CompactionEndReason, CompactionEnded,
    CompactionStarted, SessionCompacted,
};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
    SessionCompactedEvent,
};
use cordis_rs::{Event, FiberState, InjectSpec, Plugin, PluginRunContext, Service};
use core_bootstrap::LocalService;
use core_contracts::{ModelRef, PluginId, SessionId};
use core_wire::events::message::{
    AssistantMessageFinish, EventMessageCreatedProperties, EventMessageCreatedPropertiesInfo,
    EventMessageRemovedProperties, EventMessageRemovedPropertiesInfo,
};
use core_wire::events::message::{EventMessageCreated, EventMessageRemoved};
use core_wire::events::session::{
    EventSessionCreated, EventSessionCreatedProperties, EventSessionUpdated,
    EventSessionUpdatedProperties,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    convert::Infallible,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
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
/// 组合根里 `session.updated` 的合并窗口，与映射的设置一致。
const COALESCE_WINDOW: Duration = Duration::from_millis(300);
const TITLED: &str = "00000000-0000-4000-8000-000000000001";
const UNTITLED: &str = "00000000-0000-4000-8000-000000000002";
const META: &str = "00000000-0000-4000-8000-000000000003";
const MESSAGES: &str = "00000000-0000-4000-8000-000000000004";
const MISSING: &str = "00000000-0000-4000-8000-000000000005";
/// `POST /api/v1/session` 建立的会话。
const LOCAL: &str = "00000000-0000-4000-8000-000000000006";

/// 事件流在每条带会话的通知上附加的目录字段。它是流按目录过滤事件的依据，不在 `core-wire`
/// 的定义里。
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

fn message_created(frame: &Value) -> EventMessageCreatedProperties {
    assert_eq!(frame["type"], "message.created");
    let event: EventMessageCreated = wire(frame);
    event.properties
}

fn message_removed(frame: &Value) -> EventMessageRemovedProperties {
    assert_eq!(frame["type"], "message.removed");
    let event: EventMessageRemoved = wire(frame);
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
        });
    let frame = next_event(&mut running.stream, "session.compacted").await;
    assert_eq!(frame["properties"]["sessionId"], MESSAGES);
    assert_eq!(frame["properties"]["operationId"], "op-1");
    assert_eq!(frame["properties"]["revision"], "7");

    running
        .probe
        .emit::<CompactionStartedEvent>(CompactionStarted {
            session_id: SessionId::from(MESSAGES),
            operation_id: "op-1".to_owned(),
            trigger: CompactTrigger::Auto,
        });
    let frame = next_event(&mut running.stream, "session.next.compaction.started").await;
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    assert_eq!(frame["properties"]["messageID"], "compact-summary-op-1");
    assert_eq!(frame["properties"]["reason"], "auto");
    assert!(frame["properties"]["timestamp"].is_number());
    let sdk_started: codeagent_sdk::types::events::session::EventSessionNextCompactionStarted =
        serde_json::from_value(frame.clone()).expect("the SDK decodes the full started frame");
    assert_eq!(sdk_started.properties.session_id, MESSAGES);
    assert_eq!(sdk_started.properties.message_id, "compact-summary-op-1");
    assert_eq!(
        sdk_started.properties.directory.as_deref(),
        Some(running.cwd().to_string_lossy().as_ref())
    );

    let context = running
        .probe
        .0
        .lock()
        .unwrap()
        .as_ref()
        .expect("the probe plugin is active")
        .context()
        .clone();
    context
        .waterfall::<CompactionDeltaEvent, _, _>(
            CompactionDelta {
                session_id: SessionId::from(MESSAGES),
                operation_id: "op-1".to_owned(),
                text: "summary chunk".to_owned(),
            },
            |args| async move { Ok(args) },
        )
        .await
        .expect("the delta event is dispatched");
    let delta = next_event(&mut running.stream, "session.next.compaction.delta").await;
    assert_eq!(delta["properties"]["messageID"], "compact-summary-op-1");
    assert_eq!(delta["properties"]["text"], "summary chunk");
    let sdk_delta: codeagent_sdk::types::events::session::EventSessionNextCompactionDelta =
        serde_json::from_value(delta.clone()).expect("the SDK decodes the full delta frame");
    assert_eq!(sdk_delta.properties.session_id, MESSAGES);
    assert_eq!(sdk_delta.properties.text, "summary chunk");
    assert_eq!(
        sdk_delta.properties.directory.as_deref(),
        Some(running.cwd().to_string_lossy().as_ref())
    );

    context
        .waterfall::<CompactionEndedEvent, _, _>(
            CompactionEnded {
                session_id: SessionId::from(MESSAGES),
                operation_id: "op-1".to_owned(),
                message_id: Some(MessageId("compact-summary-op-1".to_owned())),
                reason: CompactionEndReason::Auto,
                error: None,
                pre_tokens: Some(120),
                post_tokens: Some(20),
                summary_text: Some("summary".to_owned()),
            },
            |args| async move { Ok(args) },
        )
        .await
        .expect("the ended event is dispatched");
    let frame = next_event(&mut running.stream, "session.next.compaction.ended").await;
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    assert_eq!(frame["properties"]["messageID"], "compact-summary-op-1");
    assert_eq!(frame["properties"]["reason"], "auto");
    assert_eq!(frame["properties"]["text"], "summary");
    assert_eq!(frame["properties"]["recent"], "");
    assert_eq!(frame["properties"]["preTokens"], 120.0_f64);
    assert_eq!(frame["properties"]["postTokens"], 20.0_f64);
    assert_eq!(frame["properties"]["summaryText"], "summary");
    let sdk_ended: codeagent_sdk::types::events::session::EventSessionNextCompactionEnded =
        serde_json::from_value(frame.clone()).expect("the SDK decodes the full ended frame");
    assert_eq!(sdk_ended.properties.session_id, MESSAGES);
    assert_eq!(sdk_ended.properties.message_id, "compact-summary-op-1");
    assert_eq!(sdk_ended.properties.text, "summary");
    assert_eq!(
        sdk_ended.properties.directory.as_deref(),
        Some(running.cwd().to_string_lossy().as_ref())
    );

    let before = running.probe.bus().observation().notifications;
    let rejected = context
        .waterfall::<CompactionEndedEvent, _, _>(
            CompactionEnded {
                session_id: SessionId::from(MESSAGES),
                operation_id: "op-rejected".to_owned(),
                message_id: None,
                reason: CompactionEndReason::Aborted,
                error: Some("rejected".to_owned()),
                pre_tokens: None,
                post_tokens: None,
                summary_text: None,
            },
            |_| async { Err(cordis_rs::CallbackError::new("rejected downstream")) },
        )
        .await;
    assert!(rejected.is_err(), "the downstream error must propagate");
    assert_eq!(
        running.probe.bus().observation().notifications,
        before,
        "a rejected waterfall must not publish an ended notification"
    );

    running.probe.emit::<CompactBoundaryEvent>(CompactBoundary {
        session_id: SessionId::from(MESSAGES),
        operation_id: "op-1".to_owned(),
    });
    let frame = next_event(&mut running.stream, "compact_boundary").await;
    assert_eq!(frame["properties"]["sessionId"], MESSAGES);
    assert_eq!(frame["properties"]["operationId"], "op-1");

    running.stop().await;
}

/// 短时间内的多次标题变更各产生一条 `session.updated`，每条都带变更后的会话标题：第一次变更
/// 立即推送，最后一次在合并窗口结束时推送，中间的被合并掉。每条通知都是 `core-wire` 定义的
/// `session.updated` 事件。
#[tokio::test]
async fn session_updated_is_coalesced() {
    let mut running = start().await;
    running.register(META, &[]).await;
    next_event(&mut running.stream, "session.created").await;
    let mut written = Vec::new();
    for title in ["v1", "v2", "v3"] {
        set_title(&running.probe, META, title).await;
        written.push(Instant::now());
    }
    // 每次写入完成时它的通知事件随即发出，所以相邻两次写入的间隔就是两条通知的间隔。
    let coalesced =
        written[1] - written[0] < COALESCE_WINDOW && written[2] - written[1] < COALESCE_WINDOW;

    // 最后一次变更的通知一定会发出；读到它为止。会话登记后标题插件可能补写初始元数据，
    // 那些通知的标题不在本测试写入的标题之列，不参与比较。
    let mut titles = Vec::new();
    while titles.last().is_none_or(|title| title != "v3") {
        let frame = next_event(&mut running.stream, "session.updated").await;
        let properties = session_updated(&frame);
        assert_eq!(properties.session_id, META);
        if ["v1", "v2", "v3"].contains(&properties.info.title.as_str()) {
            titles.push(properties.info.title);
        }
    }
    assert_eq!(titles.first().map(String::as_str), Some("v1"));
    assert_eq!(
        titles.iter().collect::<HashSet<_>>().len(),
        titles.len(),
        "a title is never pushed twice: {titles:?}"
    );
    // 三次写入都落在同一个合并窗口里时，中间那次被合并掉；机器较慢、写入跨过窗口时，
    // 每次变更各推送一次。
    let expected: Vec<String> = if coalesced {
        &["v1", "v3"][..]
    } else {
        &["v1", "v2", "v3"][..]
    }
    .iter()
    .map(|title| (*title).to_owned())
    .collect();
    assert_eq!(titles, expected);

    // 最后一次变更之后不再有通知。
    let seen = running.window().await;
    assert!(seen.iter().all(|(name, _)| name != "session.updated"));
    running.stop().await;
}

/// 追加 user 或 assistant 消息各产生一条 `message.created`，并带上消息本身；删除区间和回退为
/// 每条被移除的消息产生一条 `message.removed`；system 角色的消息不产生 `message.created`
/// （`core-wire` 没有对应的消息类型）；关闭会话产生 `session.deleted`（`session/next/closed`
/// 的对外名），它只带会话 ID。
#[tokio::test]
async fn message_and_close_events_follow_the_core_wire_definitions() {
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
        assert_eq!(properties.session_id, MESSAGES);
        let EventMessageCreatedPropertiesInfo::UserMessage(info) = properties.info else {
            panic!("a user message is carried as a core-wire user message");
        };
        assert_eq!(info.id, id);
        assert_eq!(info.session_id, MESSAGES);
        assert!(info.time.created > 0.0);
        assert!(
            info.model_id.is_empty() && info.provider_id.is_empty() && info.agent.is_empty(),
            "model, provider and agent have no source for a user message"
        );
    }

    // assistant 消息带上 token 用量与结束原因。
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
    let EventMessageCreatedPropertiesInfo::AssistantMessage(info) = message_created(&frame).info
    else {
        panic!("an assistant message is carried as a core-wire assistant message");
    };
    assert_eq!(info.id, "a1");
    assert_eq!(
        info.tokens
            .as_ref()
            .and_then(|tokens| tokens["input"].as_f64()),
        Some(12.0)
    );
    assert_eq!(info.finish, Some(AssistantMessageFinish::Completed));

    // API 出错的 assistant 消息带上错误信息，结束原因为 error。
    let mut failed = text_message("a2", MessageRole::Assistant);
    failed.is_api_error = true;
    sessions
        .append_message(&session_id, failed, None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.created").await;
    let EventMessageCreatedPropertiesInfo::AssistantMessage(info) = message_created(&frame).info
    else {
        panic!("a failed assistant message is carried as a core-wire assistant message");
    };
    assert_eq!(
        info.error.map(|error| error.message),
        Some("message a2".into())
    );
    assert_eq!(info.finish, Some(AssistantMessageFinish::Error));

    // 工具结果只通过 tool part 对外；消息头没有 tool 角色，不发成 user 消息。
    sessions
        .append_message(&session_id, text_message("t1", MessageRole::Tool), None)
        .await
        .unwrap();
    // system 角色同样没有对应的消息头；工具结果和 system 都不应产生 message.created。
    sessions
        .append_message(&session_id, text_message("s1", MessageRole::System), None)
        .await
        .unwrap();
    let seen = running.window().await;
    assert!(
        seen.iter().all(|(name, _)| name != "message.created"),
        "{seen:?}"
    );

    // 工具消息没有消息头，但删除通知仍要带 messageID，不能整条丢失。
    sessions
        .delete_message(
            &session_id,
            MessageRange {
                start: MessageId("t1".into()),
                end: MessageId("t1".into()),
            },
            None,
        )
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.removed").await;
    assert_eq!(frame["properties"]["messageID"], "t1");
    assert!(frame["properties"].get("info").is_none());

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
        assert_eq!(properties.session_id, MESSAGES);
        assert_eq!(properties.message_id, id);
        match properties.info.expect("the removed message is carried") {
            EventMessageRemovedPropertiesInfo::UserMessage(info) => assert_eq!(info.id, id),
            other => panic!("the removed message is a user message, got {other:?}"),
        }
    }

    sessions
        .rewind_message(&session_id, MessageId("m1".into()), None)
        .await
        .unwrap();
    let frame = next_event(&mut running.stream, "message.removed").await;
    assert_eq!(message_removed(&frame).message_id, "m1");

    sessions.close_session(&session_id).await.unwrap();
    let frame = next_event(&mut running.stream, "session.deleted").await;
    // 关闭映射为对外的 session.deleted；它只带会话 ID。
    assert_eq!(payload_fields(&frame), ["sessionID"]);
    assert_eq!(frame["properties"]["sessionID"], MESSAGES);
    running.stop().await;
}

/// `POST /api/v1/session` 建立的会话，它的会话与消息事件到达事件流：建立时是一次
/// `session.created`，之后标题变更、追加消息和关闭各有对应的事件。事件带会话的工作目录和
/// 本机使用者这个所有者，事件流按这两个字段过滤。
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
    assert_eq!(message_created(&frame).session_id, LOCAL);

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
    assert_eq!(message_created(&frame).session_id, LOCAL);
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
    probe
        .meta()
        .api
        .set_session_meta(SetSessionMetaParams {
            session_id: SessionId::from(session_id),
            plugin_name: "context-events-probe".into(),
            name: "custom_title".into(),
            value: json!(title),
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
