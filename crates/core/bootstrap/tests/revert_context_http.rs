//! 黑盒回归：经真实服务与 HTTP 端点回退消息后，会话上下文只保留回退点之前的消息，
//! 且回退后继续追加的新消息按正确顺序出现。

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole,
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext, Service};
use core_bootstrap::LocalService;
use core_contracts::{PluginId, SessionId};
use core_wire::responses::session::MessageWithPartsArrayWithCursor;
use core_wire::responses::session::MessageWithPartsInfo;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const AUTH: &str = "revert-context-token";
const DEADLINE: Duration = Duration::from_secs(10);
/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 保存探针插件拿到的运行上下文，用于在真实服务里追加会话消息。
#[derive(Default)]
struct Probe(Mutex<Option<PluginRunContext>>);

struct ProbePlugin;

impl Plugin for ProbePlugin {
    type Config = Arc<Probe>;
    type Input = Arc<Probe>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.revert-context-probe"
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
            .expect("session service is published")
    }
}

/// 向会话追加一条文本消息；`append_message` 是会话插件公开的服务接口。
async fn append(probe: &Probe, session_id: &SessionId, id: &str, role: MessageRole, text: &str) {
    let message = Message {
        id: MessageId(id.to_string()),
        uuid: format!("uuid-{id}"),
        role,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(text.to_string())],
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: Default::default(),
    };
    probe
        .sessions()
        .api
        .append_message(session_id, message, None)
        .await
        .expect("append message");
}

/// 启动真实服务并挂载探针插件，返回监听地址与停止句柄。
async fn start(
    directory: &std::path::Path,
) -> (
    SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<io::Result<()>>,
    Arc<Probe>,
) {
    let mut service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.revert-context-probe"),
            ProbePlugin,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
    let state = handle.settle().await.unwrap().state;
    assert_eq!(state, FiberState::Active, "probe plugin did not start");
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server, probe)
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let headers = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        socket.write_all(body.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").expect("HTTP response");
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .expect("status code");
        let value = serde_json::from_str(body).unwrap_or(Value::Null);
        (status, value)
    })
    .await
    .expect("request before deadline")
}

async fn stop_server(stop: oneshot::Sender<()>, server: tokio::task::JoinHandle<io::Result<()>>) {
    let _ = stop.send(());
    timeout(DEADLINE, server)
        .await
        .expect("server stops")
        .expect("server task")
        .expect("server result");
}

fn message_id(info: &MessageWithPartsInfo) -> &str {
    match info {
        MessageWithPartsInfo::UserMessage(message) => &message.id,
        MessageWithPartsInfo::AssistantMessage(message) => &message.id,
    }
}

#[tokio::test]
async fn revert_keeps_context_before_the_target_and_allows_new_messages() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server, probe) = start(directory.path()).await;

    // 1. 创建会话。
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    // 2. 直接经会话服务追加两轮消息（服务是真实服务，消息视图是真实视图）。
    let session_id = SessionId::from(SESSION_ID);
    append(&probe, &session_id, "u1", MessageRole::User, "first").await;
    append(
        &probe,
        &session_id,
        "a1",
        MessageRole::Assistant,
        "answer 1",
    )
    .await;
    append(&probe, &session_id, "u2", MessageRole::User, "second").await;
    append(
        &probe,
        &session_id,
        "a2",
        MessageRole::Assistant,
        "answer 2",
    )
    .await;

    // 3. 经 HTTP 回退到 u2（conversation 分支：只回退会话视图）。
    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "u2", "operation": "conversation" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    let removed = reverted["revert"]["removedMessageIDs"]
        .as_array()
        .expect("revert response carries removedMessageIDs");
    assert_eq!(
        removed,
        &vec![json!("u2"), json!("a2")],
        "回退移除目标及之后的消息: {reverted}"
    );

    // 4. 黑盒读取消息视图：上下文只剩 u1、a1，不再包含被回退的消息。
    let (status, messages) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    let decoded: MessageWithPartsArrayWithCursor =
        serde_json::from_value(messages.clone()).expect("message view decodes");
    let after_revert: Vec<String> = decoded
        .data
        .iter()
        .map(|item| message_id(&item.info).to_string())
        .collect();
    assert_eq!(
        after_revert,
        vec!["u1".to_string(), "a1".to_string()],
        "{messages}"
    );

    // 5. 回退后继续追加消息，上下文顺序保持正确（u1、a1、u3）。
    append(&probe, &session_id, "u3", MessageRole::User, "third").await;
    let (status, messages) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    let decoded: MessageWithPartsArrayWithCursor =
        serde_json::from_value(messages.clone()).expect("message view decodes");
    let after_append: Vec<String> = decoded
        .data
        .iter()
        .map(|item| message_id(&item.info).to_string())
        .collect();
    assert_eq!(
        after_append,
        vec!["u1".to_string(), "a1".to_string(), "u3".to_string()],
        "{messages}"
    );

    stop_server(stop, server).await;
}
