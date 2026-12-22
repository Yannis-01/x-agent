//! 文件历史与回退链路的**真实 HTTP 黑盒**：真实插件栈 + 真实监听端口 + 原始 HTTP/1.1 请求。
//!
//! 与 `tests/integration/codeagent_file_backup_http.rs`（假 HTTP 服务、直接向 Router 发请求）不同，
//! 这里挂真实 `HttpServerPlugin` 提供路由表，用真实 `axum` 监听器接受真实 TCP 连接，客户端用原生
//! socket 写 HTTP/1.1 报文。会话、转录、session-meta、session-history、file-backup 与 session-revert
//! 都是真实实现，只有子代理端口是替身（覆盖「父会话回退连带回退子会话文件」）。
//!
//! 覆盖的端点都是既有端点（本 PR 不新增 HTTP 端点）：
//! - `GET  /api/v1/session/{id}/files`、`turn-diffs`、`/api/v2/.../turn-diffs/summary`；
//! - `POST /api/v2/session/{id}/revert`：会话回退同时撤销锚点之后子会话改过的文件。

#[path = "support/mod.rs"]
mod support;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::file_backup::FileBackupConfig;
use codeagent_plugin_session_management::plugin::codeagent::file_backup::FileBackupPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_history::SessionHistoryPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_revert::SessionRevertPlugin;
use context_management_contracts::SessionId;
use context_management_contracts::session::Message;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use cordis_plugin_sdk::{Context, Service};
use core_contracts::{AgentId, ToolCallId};
use core_runtime_services::http_server::HttpServerService;
use serde_json::Value;
use subagent_contracts::SubagentService;
use support::real_process::{Process, boot, mount};
use tool_execution_contracts::services::tool_runtime::{ToolResultEvent, ToolResultNotice};
use tool_execution_contracts::{
    ToolAuthority, ToolCall, ToolExecutionState, ToolFileEdit, ToolInvocationReference,
    ToolInvocationResult, ToolName, ToolOutcome, ToolResult,
};

/// 测试用会话 ID（UUID 形状：端点按它做形状校验）。
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
/// 子会话 ID（同样要求 UUID 形状）。
const CHILD: &str = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";

/// 一个已经能对外服务真实 HTTP 的栈。
struct Stack {
    process: Process,
    address: SocketAddr,
    workspace: PathBuf,
    sessions: Arc<SessionService>,
    session: SessionId,
}

impl Stack {
    /// 发一个真实 HTTP 请求；`body` 为 JSON 时带 `Content-Type` 与 `Content-Length`。
    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
        request(self.address, method, path, body)
    }

    /// 追加一条消息（真实会话服务）。
    async fn append(&self, session: &SessionId, message: Message) {
        self.sessions
            .api
            .append_message(session, message, None)
            .await
            .expect("the message is appended");
    }

    /// 建一个真实会话：子会话必须也能被会话服务读到，回退才能定位它的消息区间。
    async fn create(&self, session: &SessionId) {
        self.sessions
            .api
            .create_session(CreateSessionParams {
                session_id: Some(session.clone()),
                cwd: Some(self.workspace.clone()),
                ..Default::default()
            })
            .await
            .expect("the session is created");
    }
}

/// 等会话服务稳定：挂 HTTP 服务会让会话插件重启一次，服务由新的代次重新发布。
async fn wait_for_session_service(root: &Context) -> Arc<SessionService> {
    for _ in 0..300 {
        if let Ok(service) = root.service_snapshot::<SessionService>() {
            return service;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the session service is never published");
}

/// 挂真实插件栈并把注册好的路由跑在真实监听器上。
///
/// `child` 为真时同时建一个真实子会话（父会话回退要读它的消息区间，才能回退它的文件变更）。
async fn boot_stack(home: &Path, child: bool) -> Stack {
    let mut process = boot(home, None).await;
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    // 先挂 HTTP 服务：后面的插件在 apply 时就能注册路由（缺服务时它们会跳过注册）。
    mount(
        &mut process,
        HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address")).expect("bind"),
        (),
    )
    .await;
    mount(&mut process, SessionHistoryPlugin, ()).await;
    mount(
        &mut process,
        FileBackupPlugin,
        FileBackupConfig {
            db_path: Some(home.join("file_history.db")),
            // 不做显式配置：备份应落在「数据库同目录的 file-history」。
            backup_root: None,
        },
    )
    .await;
    if child {
        let subagent = Arc::new(support::subagent_scope_ports::FakeSubagent::new());
        subagent.with_task(
            &SessionId::from(SESSION),
            CHILD,
            chrono::Utc::now() + chrono::Duration::minutes(1),
        );
        mount(
            &mut process,
            ProvideSubagent(support::subagent_scope_ports::coordination(&subagent)),
            (),
        )
        .await;
    }
    mount(&mut process, SessionRevertPlugin, ()).await;

    // 插件已经把路由注册进 HttpServerService 的路由表；用真实 socket 把这张表跑起来：
    // 真监听、真 accept、真报文，处理器与中间件都是插件里的真实实现。
    let http = process
        .root
        .get::<HttpServerService>()
        .expect("http server service");
    let router = http
        .call(|service, _| service.0.clone())
        .expect("service ref is active")
        .with_plugin_routes(Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a real loopback listener");
    let address = listener.local_addr().expect("listener address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let sessions = wait_for_session_service(&process.root).await;
    let session = SessionId::from(SESSION);
    let stack = Stack {
        process,
        address,
        workspace,
        sessions,
        session: session.clone(),
    };
    stack.create(&session).await;
    stack
        .append(
            &session,
            support::user_message("m1", "please edit the note"),
        )
        .await;
    stack
        .append(&session, support::assistant_message("m2", "editing now"))
        .await;
    if child {
        let child = SessionId::from(CHILD);
        stack.create(&child).await;
        stack
            .append(&child, support::user_message("c1", "child task"))
            .await;
        // 子会话也要有 assistant 消息：file-backup 用它定位编辑所在的消息与轮次下标。
        stack
            .append(&child, support::assistant_message("c2", "child editing"))
            .await;
    }
    stack
}

/// 提供子代理端口的极小插件：让 session-revert 看到「锚点之后派发过子代理」。
struct ProvideSubagent(Arc<SubagentService>);

impl cordis_plugin_sdk::Plugin for ProvideSubagent {
    type Config = ();
    type Input = Arc<SubagentService>;
    type PrepareError = Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        SubagentService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::clone(&self.0))
    }

    async fn apply(
        &self,
        ctx: cordis_plugin_sdk::PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::clone(input))?;
        Ok(())
    }
}

/// 原始 HTTP/1.1 请求：真的连端口、真的写报文、真的读响应。
fn request(address: SocketAddr, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
    let mut stream = TcpStream::connect(address).expect("connect to the real server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let payload = body.map(|value| value.to_string()).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream
        .write_all(request.as_bytes())
        .expect("write the request");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the response");
    parse_response(&raw)
}

/// 解析状态码与正文：`Content-Length` 直接取，`chunked` 逐块拼接。
fn parse_response(raw: &[u8]) -> (u16, String) {
    let separator = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response has a header terminator");
    let head = String::from_utf8_lossy(&raw[..separator]).into_owned();
    let body = &raw[separator + 4..];
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("status line");
    let mut headers = BTreeMap::new();
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        return (status, dechunk(body));
    }
    (status, String::from_utf8_lossy(body).into_owned())
}

/// 把 HTTP/1.1 chunked 正文拼成完整字符串。
fn dechunk(mut body: &[u8]) -> String {
    let mut text = String::new();
    while let Some(newline) = body.windows(2).position(|window| window == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&body[..newline]).trim(), 16)
            .unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = newline + 2;
        let end = start + size;
        text.push_str(&String::from_utf8_lossy(&body[start..end]));
        body = &body[(end + 2).min(body.len())..];
    }
    text
}

/// 一次编辑后的工具结果：caller 指向执行它的会话，`file_edits` 是需要记录的改动。
fn edit_result(session: &SessionId, file: &Path, tool_use_id: &str) -> ToolResultNotice {
    let caller = ToolAuthority::default()
        .caller(AgentId::new("agent-test"), session.clone(), Vec::new())
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new(tool_use_id),
        name: ToolName::new("Edit").expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let arguments = serde_json::json!({
        "file_path": file.to_string_lossy(),
        "old_string": "alpha",
        "new_string": "beta",
    });
    let result = ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(arguments)),
        None,
        Ok(ToolOutcome::Completed(ToolResult::text("edited"))),
        ToolExecutionState::Returned,
    )
    .with_file_edits(vec![ToolFileEdit::Changed {
        path: file.to_string_lossy().into_owned(),
    }]);
    ToolResultNotice {
        invocation: ToolInvocationReference::new(),
        sequence: 1,
        result: Arc::new(result),
    }
}

/// 等到备份文件真的落盘（事件订阅是异步派发）。
async fn wait_for_backup(root: &Path, session: &SessionId) {
    let directory = root.join("file-history").join(session.as_str());
    for _ in 0..200 {
        if directory.is_dir()
            && std::fs::read_dir(&directory)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("备份文件没有落到 {}（缺省备份根目录）", directory.display());
}

fn json(text: &str) -> Value {
    serde_json::from_str(text)
        .unwrap_or_else(|error| panic!("response is not JSON: {error}: {text}"))
}

/// diff 与 working-tree-diff 接受但忽略 `directory` / `workspace` 归属参数。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_diff_ignores_directory_and_workspace_bindings() {
    let home = tempfile::tempdir().expect("tempdir");
    let stack = boot_stack(home.path(), false).await;
    let (baseline_status, baseline) =
        stack.request("GET", &format!("/api/v1/session/{SESSION}/diff"), None);
    assert_eq!(baseline_status, 200, "{baseline}");
    let baseline = json(&baseline);
    for query in [
        "workspace=unknown",
        "directory=relative",
        "workspace=x&directory=y",
    ] {
        let (status, body) = stack.request(
            "GET",
            &format!("/api/v1/session/{SESSION}/diff?{query}"),
            None,
        );
        assert_eq!(status, 200, "{query}: {body}");
        assert_eq!(json(&body), baseline, "{query}: {body}");
    }
    let (status, body) = stack.request(
        "GET",
        &format!("/api/v2/session/{SESSION}/working-tree-diff?workspace=x&directory=y"),
        None,
    );
    assert_ne!(status, 400, "{body}");
    stack.process.shutdown().await;
}

/// 不存在的会话 diff 不校验存在性：按 directory 回退且不创建会话。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_diff_unknown_session_falls_back_to_directory() {
    let home = tempfile::tempdir().expect("tempdir");
    let stack = boot_stack(home.path(), false).await;
    let missing = SessionId::from("non-existent-session-id-12345");
    let (status, body) = stack.request(
        "GET",
        &format!(
            "/api/v2/session/{}/diff?directory=relative",
            missing.as_str()
        ),
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(json(&body), serde_json::json!([]), "{body}");
    assert!(
        !stack
            .sessions
            .api
            .session_exists(&missing)
            .await
            .expect("session existence query"),
        "diff 查询不应创建会话"
    );
    stack.process.shutdown().await;
}

/// 一次编辑后，真实 HTTP 能查到文件历史、轮次 diff 与轮次摘要。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_endpoints_report_the_recorded_file_history() {
    let home = tempfile::tempdir().expect("tempdir");
    let stack = boot_stack(home.path(), false).await;
    let file = stack.workspace.join("note.txt");
    // 工具已经执行完：磁盘上是编辑后的内容，`edit_result` 里的参数记录的是 old=alpha/new=beta。
    std::fs::write(&file, "beta\nsecond line\n").expect("edited file");
    stack
        .process
        .root
        .emit::<ToolResultEvent>(edit_result(&stack.session, &file, "toolu_http_1"))
        .expect("emit tool result");
    wait_for_backup(home.path(), &stack.session).await;

    let (status, body) = stack.request("GET", &format!("/api/v1/session/{SESSION}/files"), None);
    assert_eq!(status, 200, "{body}");
    let body = json(&body);
    assert_eq!(
        body["files"][0]["filePath"],
        file.to_string_lossy().as_ref()
    );

    let (status, body) = stack.request(
        "GET",
        &format!("/api/v1/session/{SESSION}/turn-diffs"),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let body = json(&body);
    let turn = &body[0];
    // JSON 数字统一是浮点：`1.0` 与整数 `1` 在 `Value` 里不相等。
    assert_eq!(turn["files"][0]["linesAdded"].as_f64(), Some(1.0), "{body}");
    assert_eq!(
        turn["files"][0]["linesRemoved"].as_f64(),
        Some(1.0),
        "{body}"
    );
    assert!(
        turn["files"][0]["hunks"][0]["lines"]
            .as_array()
            .is_some_and(|lines| !lines.is_empty()),
        "轮次 diff 带逐行 hunk：{body}"
    );

    let (status, body) = stack.request(
        "GET",
        &format!("/api/v2/session/{SESSION}/turn-diffs/summary"),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let body = json(&body);
    assert_eq!(
        body[0]["stats"]["filesChanged"].as_f64(),
        Some(1.0),
        "轮次摘要按文件聚合：{body}"
    );
    assert_eq!(body[0]["stats"]["linesAdded"].as_f64(), Some(1.0));
    assert_eq!(body[0]["stats"]["linesRemoved"].as_f64(), Some(1.0));

    stack.process.shutdown().await;
}

/// 会话回退（真实 HTTP）连带撤销锚点之后子会话改过的文件。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_session_revert_restores_the_child_session_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let stack = boot_stack(home.path(), true).await;
    let parent = stack.session.clone();
    let child = SessionId::from(CHILD);
    let child_file = stack.workspace.join("child.txt");
    // 子会话的编辑已经落盘：child.txt 从 alpha 变成 beta。
    std::fs::write(&child_file, "beta\n").expect("child edited file");
    stack
        .process
        .root
        .emit::<ToolResultEvent>(edit_result(&child, &child_file, "toolu_child_1"))
        .expect("emit the child edit");
    wait_for_backup(home.path(), &child).await;
    assert_eq!(
        std::fs::read_to_string(&child_file).expect("child file"),
        "beta\n",
        "子会话已经把文件改成了 beta"
    );

    let (status, body) = stack.request(
        "POST",
        &format!("/api/v2/session/{SESSION}/revert"),
        Some(&serde_json::json!({ "messageID": "m1" })),
    );
    assert_eq!(status, 200, "{body}");
    let body = json(&body);
    assert_eq!(
        std::fs::read_to_string(&child_file).expect("restored child file"),
        "alpha\n",
        "父会话回退经真实 HTTP 必须把子会话改过的文件写回"
    );
    assert!(
        body["revert"]["removedMessageIds"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty()),
        "会话回退应移除锚点之后的消息：{body}"
    );

    // 父会话自己的文件历史端点仍然可用（回退后仍是 200，不是 5xx）。
    let (status, files) = stack.request("GET", &format!("/api/v1/session/{SESSION}/files"), None);
    assert_eq!(status, 200, "{files}");
    let _ = parent;

    stack.process.shutdown().await;
}
