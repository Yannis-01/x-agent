//! 通过真实服务端验证：会话与消息的领域事件经组合根映射为 SSE 通知，到达客户端事件流。
//!
//! 测试挂一个探针插件取得存储服务、`SessionService`、`SessionMetaService` 和 Cordis 上下文，
//! 用它们触发真实的会话操作或直接发布领域事件，再从事件流上读取对外的
//! SSE 通知。会话一律通过存储服务的 `SessionCreator` 实现建立，这与 HTTP 接口使用的是同一条路径。
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionMetaService, SessionService,
};
use context_management_contracts::session::session_meta::SetSessionMetaParams;
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageBlock, MessageId, MessageKind, MessageRange, MessageRole,
    SessionClosedPayload, SessionCreatedPayload,
};
use context_management_contracts::{SessionCreateCommand, SessionCreator};
use cordis_rs::{Event, FiberState, InjectSpec, Plugin, PluginRunContext, Service};
use core_bootstrap::LocalService;
use core_contracts::{ModelRef, PluginId, SessionId};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{
    io::BufReader,
    net::TcpStream,
    sync::oneshot,
    time::{Duration, sleep},
};

#[path = "support/event_stream.rs"]
mod event_stream;
use event_stream::*;

const AUTH: &str = "local-context-events-test";
/// 元数据通知的尾部合并窗口，与组合根映射里的设置一致；等待窗口结束时多留一些余量。
const UPDATED_WINDOW: Duration = Duration::from_millis(500);
const CREATED: &str = "00000000-0000-4000-8000-000000000001";
const RESUMED: &str = "00000000-0000-4000-8000-000000000002";
const META: &str = "00000000-0000-4000-8000-000000000003";
const MESSAGES: &str = "00000000-0000-4000-8000-000000000004";
const MISSING: &str = "00000000-0000-4000-8000-000000000005";

/// 哨兵会话的 ID。转录后端只接受 UUID 形状的会话 ID。
fn sentinel_id(index: usize) -> String {
    format!("00000000-0000-4000-8000-{:012x}", 0x100 + index)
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
        "codeagent.context_events_probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<SqliteStore>()
            .optional::<SessionService>()
            .optional::<SessionMetaService>()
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

    fn store(&self) -> Arc<SqliteStore> {
        self.service()
    }

    fn sessions(&self) -> Arc<SessionService> {
        self.service()
    }

    fn meta(&self) -> Arc<SessionMetaService> {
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
        stop: Some(stop),
        server,
        sentinels: 0,
    }
}

impl Running {
    /// 建立会话并登记路由信息，走的是 HTTP 接口使用的同一条存储路径。
    fn create(&self, session_id: &str) {
        let session_id = SessionId::from(session_id);
        let command = SessionCreateCommand::new(&session_id, None).unwrap();
        SessionCreator::create_session(&*self.probe.store(), command).unwrap();
    }

    /// 把已建立的会话登记到会话服务，这样就可以对它追加消息、写入元数据。
    async fn register(&self, session_id: &str) -> SessionId {
        let session_id = SessionId::from(session_id);
        self.probe
            .sessions()
            .api
            .create_session(CreateSessionParams {
                session_id: Some(session_id.clone()),
                cwd: Some(self.directory.path().to_path_buf()),
                ..Default::default()
            })
            .await
            .unwrap();
        session_id
    }

    /// 用另一个会话的建立通知界定事件窗口：返回哨兵之前读到的事件。
    async fn window(&mut self) -> Vec<(String, Value)> {
        self.sentinels += 1;
        let sentinel = sentinel_id(self.sentinels);
        self.create(&sentinel);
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

/// SDV for the sources of the outward session.created notification.
/// # Brief
/// A session created through `SessionCreateService` produces session.created with source "create";
/// opening an existing session through `open_session` produces session.created with source
/// "resume"; the internal session/created domain event produces no outward notification.
#[tokio::test]
async fn session_created_carries_create_and_resume_sources() {
    let mut running = start().await;
    running.create(CREATED);
    let created = next_event(&mut running.stream, "session.created").await;
    assert_eq!(created["properties"]["sessionID"], CREATED);
    assert_eq!(created["properties"]["source"], "create");

    running.create(RESUMED);
    next_event(&mut running.stream, "session.created").await;
    let resumed = running.register(RESUMED).await;
    let sessions = running.probe.sessions();
    sessions.api.close_session(&resumed).await.unwrap();
    sessions.api.open_session(&resumed, None).await.unwrap();
    let resumed = next_event(&mut running.stream, "session.created").await;
    assert_eq!(resumed["properties"]["sessionID"], RESUMED);
    assert_eq!(resumed["properties"]["source"], "resume");

    // 领域事件 session/created 不再产生对外的 session.created，否则首轮对话会重复通知。
    running
        .probe
        .emit::<SessionCreatedEvent>(SessionCreatedPayload {
            session_id: SessionId::from(CREATED),
            cwd: running.cwd(),
        });
    let before = running.window().await;
    assert!(
        before.iter().all(|(name, _)| name != "session.created"),
        "{before:?}"
    );
    running.stop().await;
}

/// SDV for routing failures in the event mappings.
/// # Brief
/// A domain event whose session has no routing context is dropped without ending the stream;
/// the next notification still arrives.
#[tokio::test]
async fn event_without_routing_is_dropped() {
    let mut running = start().await;
    running
        .probe
        .emit::<SessionClosedEvent>(SessionClosedPayload {
            session_id: SessionId::from(MISSING),
        });
    let before = running.window().await;
    assert!(
        before.iter().all(|(name, _)| name != "session.closed"),
        "{before:?}"
    );
    running.stop().await;
}

/// SDV for the coalescing of session.updated notifications.
/// # Brief
/// Three metadata writes in quick succession produce two session.updated notifications:
/// the first write immediately and the last write when the window ends; the middle one is skipped.
#[tokio::test]
async fn session_updated_is_coalesced() {
    let mut running = start().await;
    running.create(META);
    next_event(&mut running.stream, "session.created").await;
    running.register(META).await;
    for value in ["v1", "v2", "v3"] {
        set_meta(&running.probe, META, value).await;
    }
    let before = running.window().await;
    let first = updates_in(&before);
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(
        first[0]["properties"]["changed_entries"][0]["value"], "v1",
        "{first:?}"
    );

    // 窗口结束后推送被合并的最后一条。
    sleep(UPDATED_WINDOW).await;
    let before = running.window().await;
    let last = updates_in(&before);
    assert_eq!(last.len(), 1, "{last:?}");
    assert_eq!(
        last[0]["properties"]["changed_entries"][0]["value"], "v3",
        "{last:?}"
    );
    running.stop().await;
}

/// SDV for the message and close notifications.
/// # Brief
/// Appending messages produces one message.created per message; deleting a range and rewinding
/// produce one message.removed per removed message; closing the session produces session.closed.
#[tokio::test]
async fn message_and_close_events_follow_session_operations() {
    let mut running = start().await;
    running.create(MESSAGES);
    next_event(&mut running.stream, "session.created").await;
    let session_id = running.register(MESSAGES).await;
    let sessions = running.probe.sessions();

    for id in ["m1", "m2", "m3"] {
        sessions
            .api
            .append_message(&session_id, text_message(id), None)
            .await
            .unwrap();
    }
    for id in ["m1", "m2", "m3"] {
        let created = next_event(&mut running.stream, "message.created").await;
        assert_eq!(created["properties"]["sessionID"], MESSAGES);
        assert_eq!(created["properties"]["messageID"], id);
        assert!(created["properties"]["info"]["uuid"].is_string());
    }

    sessions
        .api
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
        let removed = next_event(&mut running.stream, "message.removed").await;
        assert_eq!(removed["properties"]["sessionID"], MESSAGES);
        assert_eq!(removed["properties"]["messageID"], id);
    }

    sessions
        .api
        .rewind_message(&session_id, MessageId("m1".into()), None)
        .await
        .unwrap();
    let removed = next_event(&mut running.stream, "message.removed").await;
    assert_eq!(removed["properties"]["messageID"], "m1");

    sessions.api.close_session(&session_id).await.unwrap();
    let closed = next_event(&mut running.stream, "session.closed").await;
    assert_eq!(closed["properties"]["sessionID"], MESSAGES);
    running.stop().await;
}

fn text_message(id: &str) -> Message {
    Message {
        id: MessageId(id.into()),
        uuid: String::new(),
        role: MessageRole::User,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(format!("message {id}"))],
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    }
}

async fn set_meta(probe: &Probe, session_id: &str, value: &str) {
    probe
        .meta()
        .api
        .set_session_meta(SetSessionMetaParams {
            session_id: SessionId::from(session_id),
            plugin_name: "context-events-probe".into(),
            name: "marker".into(),
            value: json!(value),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();
}

fn updates_in(events: &[(String, Value)]) -> Vec<&Value> {
    events
        .iter()
        .filter(|(name, _)| name == "session.updated")
        .map(|(_, body)| body)
        .collect()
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
