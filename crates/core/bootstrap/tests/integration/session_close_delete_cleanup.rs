//! 通过真实回环 HTTP 黑盒验证会话删除的连带面：`DELETE /session/{id}` 在同一个请求里连带关闭挂在
//! 它下面的派发形态子代理会话（孙会话也算）、清掉该会话的数据目录，而 `fork_session` 派生出来的
//! 独立分支与无关会话都不受影响。
//!
//! 起真实的 `LocalService`（全部插件、真实转录落盘）。会话与子代理会话都经 `POST /session`
//! （`parentId`）创建，分支经 `POST /session/{id}/fork` 创建，删除只走 `DELETE /session/{id}`。
//! 关闭事件由测试插件订阅 `session-management/session/next/closed` 记录，磁盘状态直接读
//! `{config_home}/projects/<sanitize(cwd)>`；测试不调用会话服务的内部路径。

use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use context_management_contracts::SessionEventEnvelope;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::SessionCloseReason;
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

const AUTH: &str = "local-close-delete-cleanup-test";
const DEADLINE: Duration = Duration::from_secs(30);
/// 父会话、子代理会话、孙会话、无关会话。ID 只需是 UUID 形状（转录层据此拼路径）。
const PARENT: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e210";
const CHILD: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e211";
const GRANDCHILD: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e212";
const KEPT: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e213";

/// 记录型订阅方：把 `session-management/session/next/closed` 的会话与原因按发布顺序记下来。
#[derive(Clone)]
struct CloseRecorder {
    closed: Arc<Mutex<Vec<(String, SessionCloseReason)>>>,
    context: Arc<Mutex<Option<PluginRunContext>>>,
}

impl Plugin for CloseRecorder {
    type Config = CloseRecorder;
    type Input = CloseRecorder;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session-close-recorder"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        // 会话服务：补一条分叉可继承的消息用，其余断言只走 HTTP 与磁盘。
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
                    let payload = payload.properties;
                    recorder
                        .closed
                        .lock()
                        .unwrap()
                        .push((session_id.as_str().to_owned(), payload.reason));
                    Ok(())
                }
            })
            .options(ListenerOptions::global()))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

impl CloseRecorder {
    /// 会话服务：黑盒用例用它补一条消息（消息没有对外写入端点），其余断言只走 HTTP 与磁盘。
    fn sessions(&self) -> Arc<SessionService> {
        self.context
            .lock()
            .unwrap()
            .as_ref()
            .expect("the recorder plugin is active")
            .service_snapshot::<SessionService>()
            .map_err(io::Error::other)
            .expect("the session service is published")
    }

    /// 给会话追加一条用户消息：分叉要有可继承的对话。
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
    work: PathBuf,
    closed: Arc<Mutex<Vec<(String, SessionCloseReason)>>>,
    recorder: CloseRecorder,
}

/// 起真实服务，并挂一个只记录关闭事件的测试插件。
async fn start() -> Running {
    let home = tempfile::tempdir().unwrap();
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let closed = Arc::new(Mutex::new(Vec::new()));
    let mut service = LocalService::open(home.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let recorder = CloseRecorder {
        closed: Arc::clone(&closed),
        context: Arc::default(),
    };
    service
        .mount_plugin(
            PluginId::from("test.session-close-recorder"),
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
        work,
        closed,
        recorder,
    }
}

async fn stop(running: Running) {
    let _ = running.stop.send(());
    timeout(DEADLINE, running.server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// 等会话路由装配完成：服务开始监听后这些路由仍在逐个挂载。
async fn wait_ready(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, "GET", "/api/v1/session", None).await;
            if status == 200_u16 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20_u64)).await;
        }
    })
    .await
    .unwrap();
}

/// 经 HTTP 创建会话；`parent` 给出时是派发形态的子代理会话。
async fn create_session(address: SocketAddr, session_id: &str, work: &Path, parent: Option<&str>) {
    let path = format!("/api/v1/session?directory={}", work.display());
    let mut body = json!({ "sessionId": session_id });
    if let Some(parent) = parent {
        body["parentId"] = json!(parent);
    }
    let (status, created) = request(address, "POST", &path, Some(body)).await;
    assert_eq!(status, 200_u16, "{created}");
}

/// 等文件出现：创建后的转录在后台异步落盘。
async fn wait_for_file(path: &Path) {
    timeout(DEADLINE, async {
        loop {
            if path.is_file() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20_u64)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("转录未落盘：{}", path.display()));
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
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8(response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

/// SDV for the cleanup contract of session deletion over loopback HTTP.
///
/// # Brief
/// Create parent → child → grandchild as dispatched sub-agent sessions, an unrelated session and a
/// forked branch. `DELETE /session/{parent}` closes the three of the subtree (deeper level first,
/// parent last, same reason) and removes the parent's data directory together with its transcript;
/// the unrelated session keeps its data directory and the forked branch stays readable.
#[tokio::test]
async fn sdv_deleting_a_session_closes_subagent_children_and_removes_its_data_dir() {
    let running = start().await;
    let address = running.address;
    wait_ready(address).await;

    // 服务把配置根放在 `{data_dir}/.cac`，会话数据目录与转录都在它下面的项目目录里。
    let project = running
        .home
        .path()
        .join(".cac")
        .join("projects")
        .join(sanitize_path(&running.work));
    create_session(address, PARENT, &running.work, None).await;
    create_session(address, CHILD, &running.work, Some(PARENT)).await;
    create_session(address, GRANDCHILD, &running.work, Some(CHILD)).await;
    create_session(address, KEPT, &running.work, None).await;
    // 分叉要有可继承的对话：消息没有对外写入端点，这里用会话服务补一条（与既有黑盒用例同一做法）。
    running.recorder.append_user_message(PARENT, "m1").await;
    let (status, forked) = request(
        address,
        "POST",
        &format!("/api/v1/session/{PARENT}/fork"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200_u16, "{forked}");
    let forked_id = forked["id"]
        .as_str()
        .unwrap_or_else(|| panic!("分叉结果缺少会话 ID：{forked}"))
        .to_owned();

    // 主转录、子代理会话的转录（挂在父会话数据目录的 `subagents/` 下）与分叉分支的主转录都要真实落盘。
    wait_for_file(&project.join(format!("{PARENT}.jsonl"))).await;
    wait_for_file(
        &project
            .join(PARENT)
            .join("subagents")
            .join(format!("agent-{CHILD}.jsonl")),
    )
    .await;
    wait_for_file(&project.join(format!("{forked_id}.jsonl"))).await;

    // 会话数据目录里放媒体与子代理记录（真实布局）：删除必须把它们连同目录一起清掉；
    // 无关会话的数据目录不能被连带删除。
    let media = project.join(PARENT).join("media").join("images");
    std::fs::create_dir_all(&media).unwrap();
    std::fs::write(media.join("a.bin"), b"payload").unwrap();
    let kept_media = project.join(KEPT).join("media").join("images");
    std::fs::create_dir_all(&kept_media).unwrap();
    std::fs::write(kept_media.join("keep.bin"), b"payload").unwrap();

    let (status, body) = request(
        address,
        "DELETE",
        &format!("/api/v1/session/{PARENT}"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, json!(true), "{body}");

    // 关闭顺序：深层在前、父会话最后；无关会话与 fork 分支都不在关闭列表里。
    let closed = running.closed.lock().unwrap().clone();
    assert_eq!(
        closed,
        vec![
            (GRANDCHILD.to_owned(), SessionCloseReason::UserRequest),
            (CHILD.to_owned(), SessionCloseReason::UserRequest),
            (PARENT.to_owned(), SessionCloseReason::UserRequest),
        ]
    );

    // 数据目录与主转录一起消失；无关会话的数据目录还在。
    assert!(
        !project.join(PARENT).exists(),
        "删除会话必须连带清掉它的数据目录"
    );
    assert!(
        !project.join(format!("{PARENT}.jsonl")).exists(),
        "删除会话必须清掉主转录"
    );
    assert!(
        kept_media.join("keep.bin").is_file(),
        "无关会话的数据目录不能被连带删除"
    );

    // fork 派生出来的独立分支不受影响：会话与消息视图都还能读到。
    let (status, body) = request(
        address,
        "GET",
        &format!("/api/v1/session/{forked_id}"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["id"], json!(forked_id), "{body}");
    let (status, body) = request(
        address,
        "GET",
        &format!("/api/v1/session/{forked_id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");

    stop(running).await;
}
