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
use cordis_rs::{Event, FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{AgentId, PluginId, SessionId, ToolCallId};
use core_wire::responses::session::MessageWithPartsArrayWithCursor;
use core_wire::responses::session::MessageWithPartsInfo;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tool_execution_contracts::services::tool_runtime::{ToolResultEvent, ToolResultNotice};
use tool_execution_contracts::{
    ToolAuthority, ToolCall, ToolExecutionState, ToolInvocationReference, ToolInvocationResult,
    ToolName, ToolOutcome, ToolResult,
};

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

    /// 在真实服务的 Cordis 上下文上发布事件。
    fn emit<E: Event>(&self, payload: E::Args) {
        let context = self
            .0
            .lock()
            .unwrap()
            .as_ref()
            .expect("the probe plugin is active")
            .context()
            .clone();
        context.emit::<E>(payload).expect("event is dispatched");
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

fn edit_arguments(file: &std::path::Path) -> Value {
    json!({
        "file_path": file.to_string_lossy(),
        "old_string": "before\n",
        "new_string": "after\n",
    })
}

/// 构造一条 `tool.execute.result` 通知：模拟 `Edit` 已成功落盘。
fn tool_result_notice(
    session: &SessionId,
    file: &std::path::Path,
    tool_use_id: &str,
) -> ToolResultNotice {
    let caller = ToolAuthority::default()
        .caller(AgentId::new("agent-test"), session.clone(), Vec::new())
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new(tool_use_id),
        name: ToolName::new("Edit").expect("tool name"),
        arguments: Value::Null,
    });
    let result = ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(edit_arguments(file))),
        None,
        Ok(ToolOutcome::Completed(ToolResult::text("Edited note.txt"))),
        ToolExecutionState::Returned,
    );
    ToolResultNotice {
        invocation: ToolInvocationReference::new(),
        sequence: 1,
        result: Arc::new(result),
    }
}

async fn wait_for_turn_diffs(address: SocketAddr, session_id: &str) -> Value {
    for _ in 0_u32..100_u32 {
        let (status, value) = request(
            address,
            "GET",
            &format!("/api/v1/session/{session_id}/turn-diffs"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{value}");
        if value.as_array().is_some_and(|items| !items.is_empty()) {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("turn diff was not recorded before timeout");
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

#[tokio::test]
async fn file_edit_is_visible_as_turn_diff_and_restored_by_revert() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("note.txt");
    let (address, stop, server, probe) = start(directory.path()).await;

    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    // 用户消息 + 带 ToolUse 的助手消息：file-backup 用 tool_use_id 把文件变更挂到该消息上。
    let session_id = SessionId::from(SESSION_ID);
    append(&probe, &session_id, "u1", MessageRole::User, "edit note").await;
    let edit_message = Message {
        id: MessageId("a1".to_string()),
        uuid: "uuid-a1".to_string(),
        role: MessageRole::Assistant,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::ToolUse {
            id: context_management_contracts::pending_deps::ToolUseId("toolu-1".to_string()),
            name: "Edit".to_string(),
            input: edit_arguments(&file),
        }],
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
        .append_message(&session_id, edit_message, None)
        .await
        .expect("append edit message");

    // 工具已落盘：磁盘上是编辑后的内容；file-backup 从参数还原编辑前内容并备份。
    std::fs::write(&file, "after\n").unwrap();
    probe.emit::<ToolResultEvent>(tool_result_notice(&session_id, &file, "toolu-1"));

    // 1. 轮次 diff 正确记录文件、增删行与 hunk。
    let turn_diffs = wait_for_turn_diffs(address, SESSION_ID).await;
    let turn = &turn_diffs[0];
    assert_eq!(turn["userPromptPreview"], "edit note", "{turn_diffs}");
    let files = turn["files"].as_array().expect("turn files");
    assert_eq!(
        files[0]["filePath"],
        file.to_string_lossy().as_ref(),
        "{turn_diffs}"
    );
    assert!(
        files[0]["linesAdded"].as_f64().unwrap_or_default() > 0.0
            || files[0]["linesRemoved"].as_f64().unwrap_or_default() > 0.0,
        "turn diff records line changes: {turn_diffs}"
    );
    assert!(
        files[0]["hunks"]
            .as_array()
            .is_some_and(|hunks| !hunks.is_empty()),
        "turn diff records hunks: {turn_diffs}"
    );
    let typed_diffs: core_wire::responses::session::TurnDiffArray =
        serde_json::from_value(turn_diffs.clone()).expect("turn-diffs matches core-wire");
    assert_eq!(typed_diffs.len(), 1_usize);
    assert_eq!(typed_diffs[0].stats.files_changed, 1.0_f64);

    // 摘要端点：同一轮次，但不带 files/hunks。
    let (status, summary) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/turn-diffs/summary"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{summary}");
    let typed_summary: core_wire::responses::session::TurnDiffSummaryArray =
        serde_json::from_value(summary.clone()).expect("turn-diff summary matches core-wire");
    assert_eq!(typed_summary.len(), 1_usize);
    assert_eq!(typed_summary[0].user_prompt_preview, "edit note");
    assert!(
        summary[0].get("files").is_none(),
        "summary must not carry files: {summary}"
    );

    // 2. 文件列表可查询到该文件。
    let (status, files_response) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/files"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{files_response}");
    assert!(
        files_response["files"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["filePath"] == file.to_string_lossy().as_ref())
        }),
        "session files include the edited file: {files_response}"
    );

    // 3. 工具之后文件又被改动；回退应恢复 PostToolUse 时的编辑前内容。
    std::fs::write(&file, "changed\n").unwrap();
    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "a1", "operation": "both" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "before\n",
        "回退恢复编辑前文件内容: {reverted}"
    );
    assert_eq!(
        reverted["revert"]["removedMessageIDs"],
        json!(["a1"]),
        "{reverted}"
    );

    // 4. 已回退的变更不再出现在 turn diff；会话视图也只剩 u1。
    let (status, turn_diffs) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/turn-diffs"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{turn_diffs}");
    assert!(
        turn_diffs.as_array().is_some_and(|items| items.is_empty()),
        "reverted changes disappear from turn diff: {turn_diffs}"
    );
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
    let ids: Vec<String> = decoded
        .data
        .iter()
        .map(|item| message_id(&item.info).to_string())
        .collect();
    assert_eq!(ids, vec!["u1".to_string()], "{messages}");

    stop_server(stop, server).await;
}

#[tokio::test]
async fn revert_replays_from_sqlite_after_restart_and_restores_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("restart-note.txt");

    // 第一次启动：写入会话消息与文件变更，然后正常停止服务。
    let (address, stop, server, probe) = start(directory.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let session_id = SessionId::from(SESSION_ID);
    append(&probe, &session_id, "u1", MessageRole::User, "edit note").await;
    let edit_message = Message {
        id: MessageId("a1".to_string()),
        uuid: "uuid-a1".to_string(),
        role: MessageRole::Assistant,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::ToolUse {
            id: context_management_contracts::pending_deps::ToolUseId("toolu-restart".to_string()),
            name: "Edit".to_string(),
            input: edit_arguments(&file),
        }],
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
        .append_message(&session_id, edit_message, None)
        .await
        .expect("append edit message");
    std::fs::write(&file, "after\n").unwrap();
    probe.emit::<ToolResultEvent>(tool_result_notice(&session_id, &file, "toolu-restart"));
    let before_restart = wait_for_turn_diffs(address, SESSION_ID).await;
    assert!(
        before_restart
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    stop_server(stop, server).await;

    // 第二次启动：同一数据目录，先经 HTTP 触发会话恢复，再回退。
    let (address, stop, server, _probe) = start(directory.path()).await;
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
    let restored: Vec<String> = decoded
        .data
        .iter()
        .map(|item| message_id(&item.info).to_string())
        .collect();
    assert_eq!(
        restored,
        vec!["u1".to_string(), "a1".to_string()],
        "重启后可达历史视图: {messages}"
    );

    // SQLite 中的文件变更跨重启保留，回退仍能查到该变更。
    let (status, turn_diffs) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/turn-diffs"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{turn_diffs}");
    assert!(
        turn_diffs.as_array().is_some_and(|items| !items.is_empty()),
        "重启后文件变更仍可从 SQLite 查询: {turn_diffs}"
    );

    std::fs::write(&file, "changed-after-restart\n").unwrap();
    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "a1", "operation": "both" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "before\n",
        "重启后回退仍按 SQLite 备份恢复文件: {reverted}"
    );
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
    let after: Vec<String> = decoded
        .data
        .iter()
        .map(|item| message_id(&item.info).to_string())
        .collect();
    assert_eq!(
        after,
        vec!["u1".to_string()],
        "重启后回退的可达视图: {messages}"
    );

    let (status, turn_diffs) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/turn-diffs"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{turn_diffs}");
    assert!(
        turn_diffs.as_array().is_some_and(|items| items.is_empty()),
        "重启后回退的变更被标记为已回退: {turn_diffs}"
    );

    stop_server(stop, server).await;
}
