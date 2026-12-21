//! 会话工作目录黑盒：真实服务 + 真实回环 HTTP。
//!
//! 覆盖创建目录（A）→ `cd` 到真实目录（B）之后：
//! - `POST /session/{id}/cd` 与 `GET /session/{id}` 的当前目录是 B；
//! - `POST /session/{id}/fork` 出的新会话目录、创建目录（重新读取详情）与转录落点都在 B
//!   的项目目录下；
//! - `DELETE /session/{id}` 的关闭事件载荷 `cwd` 是 B（不再是 `None`）。

use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use context_management_contracts::SessionEventEnvelope;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageId,
};
use cordis_rs::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{PluginId, SessionId};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "local-session-cwd-blackbox";
const SOURCE: &str = "5a1b2c3d-4e5f-4678-89ab-cdef01234560";
const DEADLINE: Duration = Duration::from_secs(30);

/// 记录关闭事件载荷 `cwd`，并提供补消息用的会话服务（消息没有对外写入端点）。
#[derive(Clone)]
struct Recorder {
    closed: Arc<Mutex<Vec<(String, Option<PathBuf>)>>>,
    context: Arc<Mutex<Option<PluginRunContext>>>,
}

impl Plugin for Recorder {
    type Config = Recorder;
    type Input = Recorder;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session-cwd-blackbox"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        *input.context.lock().unwrap() = Some(context.clone());
        let recorder = input.clone();
        context
            .on(Listener::<SessionClosedEvent>::observer(move |_, payload| {
                let recorder = recorder.clone();
                async move {
                    let session_id = payload.session_id();
                    recorder
                        .closed
                        .lock()
                        .unwrap()
                        .push((session_id.as_str().to_owned(), payload.properties.cwd));
                    Ok(())
                }
            })
            .options(ListenerOptions::global()))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

impl Recorder {
    fn sessions(&self) -> Arc<SessionService> {
        self.context
            .lock()
            .unwrap()
            .as_ref()
            .expect("recorder plugin active")
            .service_snapshot::<SessionService>()
            .map_err(io::Error::other)
            .expect("session service published")
    }

    async fn append_user_message(&self, session_id: &str, id: &str) {
        let mut message = Message::User(ConversationMessage::new(vec![MessageBlock::Text {
            text: format!("message {id}"),
        }]));
        message.conversation_mut().unwrap().head.id = MessageId(id.into());
        self.sessions()
            .api
            .append_message(&SessionId::from(session_id), message, None)
            .await
            .unwrap();
    }
}

struct Running {
    address: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    server: JoinHandle<io::Result<()>>,
    home: tempfile::TempDir,
    recorder: Recorder,
}

async fn start() -> Running {
    let home = tempfile::tempdir().unwrap();
    let work = home.path().join("created");
    std::fs::create_dir_all(&work).unwrap();
    let mut service = LocalService::open(home.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let recorder = Recorder {
        closed: Arc::default(),
        context: Arc::default(),
    };
    service
        .mount_plugin(
            PluginId::from("test.session-cwd-blackbox"),
            recorder.clone(),
            recorder.clone(),
        )
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    Running {
        address,
        stop,
        server,
        home,
        recorder,
    }
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\n\
             Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8(response).unwrap();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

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

async fn wait_for_file(path: &Path) {
    timeout(DEADLINE, async {
        loop {
            if path.is_file() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("转录未落盘：{}", path.display()));
}

async fn stop(running: Running) {
    let _ = running.stop.send(());
    timeout(DEADLINE, running.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// 真实 HTTP 黑盒：`cd` 后的 fork 继承真实目录，关闭事件带出当前目录。
#[tokio::test]
async fn cd_then_fork_inherits_real_directory_and_close_reports_cwd() {
    let running = start().await;
    let address = running.address;
    wait_ready(address).await;
    let a = running.home.path().join("created");
    let b = running.home.path().join("moved");
    std::fs::create_dir_all(&b).unwrap();
    let a_text = a.to_string_lossy().into_owned();
    let b_text = b.to_string_lossy().into_owned();

    let create_path = format!("/api/v1/session?directory={}", percent_encode(&a_text));
    let (status, created) = request(
        address,
        "POST",
        &create_path,
        Some(json!({ "sessionId": SOURCE })),
    )
    .await;
    assert_eq!(status, 200, "create session: {created}");
    assert_eq!(created["directory"], a_text);

    let (status, changed) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SOURCE}/cd"),
        Some(json!({ "directory": b_text, "trust": true })),
    )
    .await;
    assert_eq!(status, 200, "cd: {changed}");
    assert_eq!(changed["directory"], b_text);

    let (status, detail) =
        request(address, "GET", &format!("/api/v2/session/{SOURCE}"), None).await;
    assert_eq!(status, 200, "session detail: {detail}");
    assert_eq!(detail["directory"], b_text);

    running.recorder.append_user_message(SOURCE, "m1").await;
    let (status, forked) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SOURCE}/fork"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "fork: {forked}");
    let forked_id = forked["id"]
        .as_str()
        .unwrap_or_else(|| panic!("fork response missing id: {forked}"))
        .to_owned();
    assert_eq!(
        forked["directory"], b_text,
        "fork inherits the source real directory"
    );
    let (status, forked_detail) = request(
        address,
        "GET",
        &format!("/api/v2/session/{forked_id}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "fork detail: {forked_detail}");
    assert_eq!(forked_detail["directory"], b_text);

    let project = running.home.path().join("projects").join(sanitize_path(&b));
    wait_for_file(&project.join(format!("{forked_id}.v2.jsonl"))).await;
    assert!(
        !running
            .home
            .path()
            .join("projects")
            .join(sanitize_path(&a))
            .join(format!("{forked_id}.v2.jsonl"))
            .exists(),
        "fork transcript must not stay in the created directory project"
    );

    let (status, deleted) = request(
        address,
        "DELETE",
        &format!("/api/v2/session/{SOURCE}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "delete session: {deleted}");
    let closed = timeout(DEADLINE, async {
        loop {
            if let Some((_, cwd)) = running
                .recorder
                .closed
                .lock()
                .unwrap()
                .iter()
                .find(|(session, _)| session == SOURCE)
                .cloned()
            {
                break cwd;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("close event emitted");
    assert_eq!(closed.as_deref(), Some(Path::new(&b_text)));

    stop(running).await;
}
