//! 黑盒回归：经真实服务端与 v2 接口回退消息后，事件通道推送的每条 `message.removed` 都能按
//! 公开契约解码，客户端据此把消息从会话视图里移除。
//!
//! 用例只使用 HTTP（创建会话、回退、订阅事件）与真实会话服务（追加消息），不接触插件内部；
//! 解码断言使用客户端 SDK 由同一份契约生成的消息结构，回退前这类载荷带 `parentID: null`，
//! 整帧解码失败。
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageHead,
    MessageHeadExt, MessageId,
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::PluginId;
use core_wire::events::message::EventMessageRemovedProperties;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const AUTH: &str = "revert-removal-events-test";
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f4";
const DEADLINE: Duration = Duration::from_secs(10);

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
        "codeagent.revert-removal-events-probe"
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

/// 启动真实服务并挂载探针插件。
async fn start(directory: &Path) -> (SocketAddr, oneshot::Sender<()>, Arc<Probe>) {
    let mut service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.revert-removal-events-probe"),
            ProbePlugin,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
    let state = handle.settle().await.unwrap().state;
    assert_eq!(state, FiberState::Active, "probe plugin did not start");
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, probe)
}

/// 把目录写成查询参数：统一用斜杠，转义冒号和空格。
fn query_value(directory: &Path) -> String {
    directory
        .to_string_lossy()
        .replace('\\', "/")
        .replace(':', "%3A")
        .replace(' ', "%20")
}

/// 一次 HTTP 请求：返回状态码与 JSON 正文。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let headers = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").expect("HTTP response");
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .expect("status code");
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .expect("request before deadline")
}

/// 打开客户端事件流；服务尚未开始监听时重试。
async fn open_stream(address: SocketAddr, directory: &Path) -> BufReader<TcpStream> {
    timeout(DEADLINE, async {
        loop {
            if let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), TcpStream::connect(address)).await
            {
                let _ = stream.set_nodelay(true);
                let request = format!(
                    "GET /api/v2/event?workspace={} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n",
                    query_value(directory)
                );
                if stream.write_all(request.as_bytes()).await.is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut first_line = String::new();
                    let mut accepted = false;
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        if first_line.is_empty() {
                            first_line = line.clone();
                            accepted = first_line.contains("200");
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    if accepted {
                        return reader;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the event stream did not open")
}

/// 读取一条事件帧：返回事件名与 data 正文。
async fn next_frame(reader: &mut BufReader<TcpStream>) -> (String, Value) {
    let found = timeout(DEADLINE, async {
        let mut event = String::new();
        let mut data: Vec<String> = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 {
                return None;
            }
            let line = line.trim_end_matches(['\r', '\n']).to_owned();
            if let Some(name) = line.strip_prefix("event: ") {
                event = name.trim().to_owned();
            } else if let Some(value) = line.strip_prefix("data: ") {
                data.push(value.to_owned());
            }
            if line.is_empty() && !data.is_empty() {
                return Some((event.clone(), data.join("\n")));
            }
        }
    })
    .await
    .expect("a frame before deadline")
    .expect("the stream closed early");
    let body = serde_json::from_str(&found.1).expect("the frame data is JSON");
    (found.0, body)
}

/// 一条带指定 ID 的会话消息；回退按这个 ID 定位消息。
fn identified(id: &str, content: Vec<MessageBlock>) -> ConversationMessage {
    ConversationMessage {
        head: MessageHead {
            id: MessageId(id.to_string()),
            uuid: format!("uuid-{id}"),
            ..MessageHead::new()
        },
        ..ConversationMessage::new(content)
    }
}

/// 经会话服务追加一条文本消息；`wrap` 选择用户侧还是助手侧。
async fn append(
    probe: &Probe,
    session_id: &SessionId,
    id: &str,
    wrap: fn(ConversationMessage) -> Message,
    text: &str,
) {
    let message = wrap(identified(
        id,
        vec![MessageBlock::Text {
            text: text.to_string(),
        }],
    ));
    probe
        .sessions()
        .api
        .append_message(session_id, message, None)
        .await
        .expect("append message");
}

/// SDV for the removal notifications on the client event stream.
/// # Brief
/// Reverting a message through the HTTP route removes the target and everything after it; the
/// client event stream reports each removal, and every reported message decodes as the SDK message
/// structure (no `parentID` placeholder that the contract cannot express).
#[tokio::test]
async fn sdv_revert_removals_reach_the_event_stream_and_decode() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, probe) = start(directory.path()).await;

    let (status, created) = request(
        address,
        "POST",
        &format!(
            "/api/v2/session?directory={}",
            query_value(directory.path())
        ),
        Some(json!({ "sessionId": SESSION })),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    // 真实会话视图：两轮对话，回退到第二轮的用户消息。
    let session_id = SessionId::from(SESSION);
    append(&probe, &session_id, "u1", Message::User, "first").await;
    append(&probe, &session_id, "a1", Message::Assistant, "answer 1").await;
    append(&probe, &session_id, "u2", Message::User, "second").await;
    append(&probe, &session_id, "a2", Message::Assistant, "answer 2").await;

    let mut events = open_stream(address, directory.path()).await;

    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/revert"),
        Some(json!({ "messageID": "u2", "operation": "conversation" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    assert_eq!(
        reverted["revert"]["removedMessageIds"],
        json!(["u2", "a2"]),
        "{reverted}"
    );

    // 事件流必须逐条报告被移除的消息，且每条都能按客户端契约解码。
    let mut removed: Vec<(Value, bool)> = Vec::new();
    let reverted_event = loop {
        let (name, body) = next_frame(&mut events).await;
        match name.as_str() {
            "message.removed" => {
                let properties = &body["properties"];
                let decoded =
                    serde_json::from_value::<EventMessageRemovedProperties>(properties.clone());
                assert!(
                    decoded.is_ok(),
                    "removal payload must decode as the SDK message structure: {decoded:?} {body}"
                );
                let has_parent = properties["info"].get("parentID").is_some();
                removed.push((properties.clone(), has_parent));
            }
            "session.reverted" => break body,
            _ => {}
        }
    };
    assert_eq!(reverted_event["properties"]["messageID"], "u2");

    assert_eq!(
        removed.len(),
        2_usize,
        "每条被移除的消息各一条通知: {removed:?}"
    );
    let ids: Vec<&str> = removed
        .iter()
        .map(|(properties, _)| properties["messageID"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ids, ["u2", "a2"]);
    for (properties, has_parent) in &removed {
        assert_eq!(properties["sessionID"], SESSION, "{properties}");
        assert!(
            !has_parent,
            "会话侧的消息结构里没有可表达的父消息: {properties}"
        );
        let role = properties["info"]["role"].as_str().unwrap();
        assert!(matches!(role, "user" | "assistant"), "{properties}");
    }

    let _ = stop.send(());
}
