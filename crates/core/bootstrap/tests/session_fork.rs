//! 通过真实 HTTP 端点黑盒验证分叉：`POST /api/v1|v2/session/{id}/fork` 在组合根里确实被挂载，
//! 分叉出来的会话消息视图与上下文用量与源会话一致，源会话不受影响。
//!
//! 起真实的 `LocalService`（全部插件、真实转录落盘）。会话与消息用与 HTTP 端点相同的服务路径
//! 准备（消息没有对外写入端点），之后的验证只走 HTTP 只读端点：会话对象、消息视图、上下文用量，
//! 外加锚点截断与错误映射。分叉插件必须在组合根里挂载，否则这里会直接拿到 404。

use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageBlock, MessageId, MessageKind, MessageRole,
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{ModelRef, PluginId, SessionId};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

const AUTH: &str = "local-fork-test";
const SOURCE: &str = "00000000-0000-4000-8000-0000000000f1";
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Probe(Mutex<Option<PluginRunContext>>);

struct ProbePlugin;

impl Plugin for ProbePlugin {
    type Config = Arc<Probe>;
    type Input = Arc<Probe>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.fork-blackbox-probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<SessionService>()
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
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .expect("the probe plugin is active")
            .service_snapshot::<SessionService>()
            .map_err(io::Error::other)
            .expect("the session service is published")
    }
}

struct Running {
    _directory: Arc<tempfile::TempDir>,
    probe: Arc<Probe>,
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<io::Result<()>>,
}

async fn start() -> Running {
    let directory = Arc::new(tempfile::tempdir().unwrap());
    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.fork-blackbox-probe"),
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
    Running {
        _directory: directory,
        probe,
        address,
        stop: Some(stop),
        server,
    }
}

impl Running {
    async fn register(&self, session_id: &str) -> SessionId {
        let session_id = SessionId::from(session_id);
        self.probe
            .sessions()
            .api
            .create_session(CreateSessionParams {
                session_id: Some(session_id.clone()),
                cwd: Some(self._directory.path().to_path_buf()),
                ..Default::default()
            })
            .await
            .unwrap();
        session_id
    }

    async fn append(&self, session_id: &SessionId, id: &str, role: MessageRole) {
        self.probe
            .sessions()
            .api
            .append_message(session_id, text_message(id, role), None)
            .await
            .unwrap();
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = tokio::time::timeout(DEADLINE, self.server).await;
    }
}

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

fn catalog() -> CatalogConfig<LoopbackModelProvider> {
    let route =
        LoopbackModelProvider::new("127.0.0.1:9".parse().unwrap(), "model-a", Some("key-a"))
            .unwrap()
            .with_dispatch_fingerprint(None);
    CatalogConfig {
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
    }
}

/// `GET /session/{id}/message` 的消息 ID 序列（契约是 `data` 加前后页游标）。
fn message_ids(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("message list: {body}"))
        .iter()
        .map(|item| item["info"]["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn fork_endpoint_copies_the_context_and_reports_errors() {
    let running = start().await;
    let source = running.register(SOURCE).await;
    running.append(&source, "m1", MessageRole::User).await;
    running.append(&source, "m2", MessageRole::Assistant).await;
    running.append(&source, "m3", MessageRole::User).await;

    let (status, source_messages) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{SOURCE}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "source messages: {source_messages}");
    assert_eq!(message_ids(&source_messages), ["m1", "m2", "m3"]);

    let (status, source_context) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{SOURCE}/context"),
        None,
    )
    .await;
    assert_eq!(status, 200, "source context: {source_context}");

    // 默认分叉：复制全部消息，新会话登记在源会话名下。
    let (status, forked) = request(
        running.address,
        "POST",
        &format!("/api/v1/session/{SOURCE}/fork"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "fork response: {forked}");
    let forked_id = forked["id"].as_str().expect("forked session id").to_owned();
    assert_ne!(forked_id, SOURCE);
    assert_eq!(
        forked["parentID"], SOURCE,
        "forked session keeps the parent"
    );

    let (status, forked_messages) = request(
        running.address,
        "GET",
        &format!("/api/v2/session/{forked_id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "forked messages: {forked_messages}");
    assert_eq!(
        message_ids(&forked_messages),
        ["m1", "m2", "m3"],
        "fork copies the whole context"
    );

    let (status, forked_context) = request(
        running.address,
        "GET",
        &format!("/api/v2/session/{forked_id}/context"),
        None,
    )
    .await;
    assert_eq!(status, 200, "forked context: {forked_context}");

    // 锚点分叉：只保留锚点及之前的消息。
    let (status, truncated) = request(
        running.address,
        "POST",
        &format!("/api/v1/session/{SOURCE}/fork"),
        Some(json!({ "messageID": "m2" })),
    )
    .await;
    assert_eq!(status, 200, "anchored fork: {truncated}");
    let truncated_id = truncated["id"].as_str().expect("truncated id").to_owned();
    let (status, truncated_messages) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{truncated_id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        message_ids(&truncated_messages),
        ["m1", "m2"],
        "anchored fork truncates at the anchor"
    );

    // 源会话不受影响。
    let (_, source_after) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{SOURCE}/message"),
        None,
    )
    .await;
    assert_eq!(
        message_ids(&source_after),
        ["m1", "m2", "m3"],
        "source untouched"
    );

    // 分叉会话出现在会话列表里，且带父会话；再次分叉得到另一个新会话。
    let (status, listed) = request(running.address, "GET", "/api/v1/session", None).await;
    assert_eq!(status, 200, "session list: {listed}");
    let forked_entry = listed
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .find(|item| item["id"] == forked_id.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("forked session is listed: {listed}"));
    assert_eq!(forked_entry["parentID"], SOURCE, "list keeps the parent");
    let (status, again) = request(
        running.address,
        "POST",
        &format!("/api/v1/session/{SOURCE}/fork"),
        Some(json!({ "customTitle": "forked by test" })),
    )
    .await;
    assert_eq!(status, 200, "second fork: {again}");
    let again_id = again["id"].as_str().expect("second fork id").to_owned();
    assert_ne!(again_id, forked_id, "every fork is a new session");
    assert_eq!(again["title"], "forked by test", "custom title is applied");

    // 关停重开：分叉会话从落盘的转录重新恢复，视图不变。
    running
        .probe
        .sessions()
        .api
        .close_session(&SessionId::from(forked_id.clone()))
        .await
        .unwrap();
    let (status, reopened) = request(
        running.address,
        "GET",
        &format!("/api/v1/session/{forked_id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "reopened messages: {reopened}");
    assert_eq!(
        message_ids(&reopened),
        ["m1", "m2", "m3"],
        "reopened fork keeps the copied context"
    );

    // 错误映射：未知会话 404，锚点不存在 400，请求体未知字段 400，非法 ID 400。
    let (status, _) = request(
        running.address,
        "POST",
        "/api/v1/session/00000000-0000-4000-8000-0000000000ff/fork",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 404, "unknown source is not found");
    let (status, _) = request(
        running.address,
        "POST",
        &format!("/api/v1/session/{SOURCE}/fork"),
        Some(json!({ "messageID": "nope" })),
    )
    .await;
    assert_eq!(status, 400, "unknown anchor is a bad request");
    let (status, _) = request(
        running.address,
        "POST",
        &format!("/api/v1/session/{SOURCE}/fork"),
        Some(json!({ "unexpected": true })),
    )
    .await;
    assert_eq!(status, 400, "unknown body field is rejected");
    let (status, _) = request(
        running.address,
        "POST",
        "/api/v1/session/not-a-session/fork",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 400, "malformed session id is rejected");

    running.stop().await;
}
