//! 黑盒回归：真实服务端 + HTTP/SSE + 会话服务。
//!
//! - `cd` 到 B 后写元数据：`session.updated` 投递到 B 工作区流，`info.directory` 为新目录 B。
//! - 目标工作区观察者拒绝绑定：`cd` 返回失败并回滚，会话目录仍为 A；撤掉拒绝后重试成功改绑 B，
//!   后续元数据事件投递到 B 且目录为 B。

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
use core_runtime_services::event_scopes::{
    EventScopeBinding, EventScopesService, normalize_workspace,
};
use core_wire::events::session::EventSessionUpdatedProperties;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const AUTH: &str = "session-cwd-events-blackbox";
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f5";
const DEADLINE: Duration = Duration::from_secs(10);

/// 保存探针插件拿到的运行上下文，用于在真实服务里准备会话消息。
#[derive(Default)]
struct Probe(Mutex<Option<PluginRunContext>>);

struct ProbePlugin;

impl Plugin for ProbePlugin {
    type Config = Arc<Probe>;
    type Input = Arc<Probe>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.session-cwd-blackbox-probe"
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

/// 启动真实服务并挂载探针插件；返回本地地址与根 Cordis 上下文。
async fn start(
    directory: &Path,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    Arc<Probe>,
    cordis_rs::Context,
) {
    let mut service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let root = service.cordis_context();
    let probe = Arc::new(Probe::default());
    let handle = service
        .mount_plugin(
            PluginId::from("codeagent.session-cwd-blackbox-probe"),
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
    (address, stop, probe, root)
}

/// 等会话路由装配完成。
async fn wait_ready(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, "GET", "/api/v1/session", None).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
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

/// 打开指定工作区的客户端事件流。
async fn open_stream(address: SocketAddr, workspace: &Path) -> BufReader<TcpStream> {
    timeout(DEADLINE, async {
        loop {
            if let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), TcpStream::connect(address)).await
            {
                let _ = stream.set_nodelay(true);
                let request = format!(
                    "GET /api/v2/event?workspace={} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n",
                    query_value(workspace)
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
                let name = event.clone();
                event.clear();
                return Some((name, data.join("\n")));
            }
        }
    })
    .await
    .expect("a frame before deadline")
    .expect("the stream closed early");
    let body = serde_json::from_str(&found.1).expect("the frame data is JSON");
    (found.0, body)
}

/// 等待本会话指定标题的 `session.updated` 并返回业务 properties；历史重放里可能先出现
/// 目录切换本身触发的旧元数据更新，按本次写入的标题过滤。
async fn next_session_updated(reader: &mut BufReader<TcpStream>, title: &str) -> Value {
    loop {
        let (name, body) = next_frame(reader).await;
        if name == "session.updated"
            && body["properties"]["sessionID"] == SESSION
            && body["properties"]["info"]["title"] == title
        {
            return body["properties"].clone();
        }
    }
}

/// 一条用户文本消息。
fn user_message(id: &str, text: &str) -> Message {
    let head = MessageHead {
        id: MessageId(id.to_owned()),
        uuid: format!("uuid-{id}"),
        ..MessageHead::new()
    };
    let message = ConversationMessage {
        head,
        ..ConversationMessage::new(vec![MessageBlock::Text {
            text: text.to_owned(),
        }])
    };
    Message::User(message)
}

/// 经真实会话服务追加一条用户消息，让会话落盘并允许后续写元数据。
async fn append_message(probe: &Probe, text: &str) {
    probe
        .sessions()
        .api
        .append_message(&SessionId::from(SESSION), user_message("u1", text), None)
        .await
        .expect("append message");
}

/// 创建会话、cd 到目标目录、在目标工作区流上等待一次由元数据写入触发的 `session.updated`。
async fn assert_metadata_update_on_workspace(
    address: SocketAddr,
    probe: &Probe,
    target: &Path,
    title: &str,
) {
    let target_text = target.to_string_lossy().into_owned();
    let mut stream = open_stream(address, target).await;
    let (status, body) = request(
        address,
        "PATCH",
        &format!("/api/v2/session/{SESSION}"),
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let properties = next_session_updated(&mut stream, title).await;
    let decoded: EventSessionUpdatedProperties = serde_json::from_value(properties.clone())
        .expect("session.updated decodes as wire contract");
    assert_eq!(decoded.session_id, SESSION);
    assert_eq!(
        decoded.info.directory, target_text,
        "session.updated should carry the switched directory: {properties}"
    );
    assert_eq!(decoded.info.title, title, "{properties}");
    let _ = probe;
}

/// 建一个位于 `directory` 的真实会话并追加一条消息让它落盘。
async fn create_materialized_session(address: SocketAddr, probe: &Probe, directory: &Path) {
    let (status, created) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={}", query_value(directory)),
        Some(json!({ "sessionId": SESSION })),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(
        created["directory"],
        directory.to_string_lossy().as_ref(),
        "{created}"
    );
    append_message(probe, "hello").await;
}

/// SDV for cwd change session.updated directory and workspace routing through loopback HTTP + SSE.
/// # Brief
/// A session created in A is moved to B; a metadata update afterwards reaches the B workspace
/// event stream and its `session.updated` info.directory is B.
#[tokio::test]
async fn sdv_cwd_change_routes_session_updated_to_new_workspace_with_new_directory() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (address, stop, probe, _cordis) = start(&data).await;
    wait_ready(address).await;
    create_materialized_session(address, &probe, &a).await;

    let (status, moved) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/cd"),
        Some(json!({
            "directory": b.to_string_lossy(),
            "trust": true
        })),
    )
    .await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved["directory"], b.to_string_lossy().as_ref(), "{moved}");

    assert_metadata_update_on_workspace(address, &probe, &b, "after-cd").await;
    let _ = stop.send(());
}

/// SDV for rejected scope rebind rollback and retry through loopback HTTP + SSE.
/// # Brief
/// Rejecting the B workspace observer makes cd B fail with 500 and leaves the session directory at
/// A; removing the rejection lets cd B retry succeed and subsequent session.updated reaches B with
/// directory B.
#[tokio::test]
async fn sdv_rejected_scope_rebind_fails_cd_and_retry_succeeds() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (address, stop, probe, cordis) = start(&data).await;
    wait_ready(address).await;
    create_materialized_session(address, &probe, &a).await;

    let scopes = cordis
        .get::<EventScopesService>()
        .expect("event scopes service is published")
        .call(|service, _| service.clone())
        .unwrap();
    let reject_key = normalize_workspace(&b.to_string_lossy()).unwrap();
    let reject = scopes
        .0
        .observe(Arc::new(move |binding: EventScopeBinding| {
            if binding.origin().workspace.as_deref() == Some(reject_key.as_str()) {
                Err("workspace observer rejected".into())
            } else {
                Ok(())
            }
        }))
        .unwrap();

    let cd_body = json!({
        "directory": b.to_string_lossy(),
        "trust": true
    });
    let (status, failed) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/cd"),
        Some(cd_body.clone()),
    )
    .await;
    assert_eq!(status, 500, "{failed}");
    let (status, detail) =
        request(address, "GET", &format!("/api/v2/session/{SESSION}"), None).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(
        detail["directory"],
        a.to_string_lossy().as_ref(),
        "failed cd rollback keeps the session in A: {detail}"
    );

    drop(reject);
    let (status, moved) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION}/cd"),
        Some(cd_body),
    )
    .await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved["directory"], b.to_string_lossy().as_ref(), "{moved}");
    assert_metadata_update_on_workspace(address, &probe, &b, "after-retry").await;
    let _ = stop.send(());
}
