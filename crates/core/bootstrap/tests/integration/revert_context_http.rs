//! 黑盒回归：经真实服务与 HTTP 端点回退消息后，会话上下文只保留回退点之前的消息，
//! 且回退后继续追加的新消息按正确顺序出现。

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, ConversationMessage, ConversationMessageExt, Message,
    MessageBlock, MessageHead, MessageHeadExt, MessageId,
};
use cordis_rs::{Event, FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{AgentId, CallContext, PluginId, SessionId, ToolCallId};
use core_wire::responses::session::MessageWithPartsArrayWithCursor;
use core_wire::responses::session::MessageWithPartsInfo;
use core_wire::responses::session::SessionRevertResponse200;
use serde_json::{Value, json};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tool_execution_contracts::services::tool_runtime::{ToolResultEvent, ToolResultNotice};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolExecutionState, ToolFileEdit,
    ToolGateway, ToolInvocationReference, ToolInvocationResult, ToolName, ToolOutcome,
    ToolPreparation, ToolResult, ToolRuntimeService,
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

/// 一条带指定 ID 的会话消息，其余字段取默认值；回退和编辑按这个 ID 定位消息。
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

/// 向会话追加一条文本消息；`role` 选择它是用户侧还是助手侧的消息。
/// `append_message` 是会话插件公开的服务接口。
async fn append(
    probe: &Probe,
    session_id: &SessionId,
    id: &str,
    role: fn(ConversationMessage) -> Message,
    text: &str,
) {
    let message = role(identified(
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

/// 契约的 `revert.diff` 是字符串；测试里解析它承载的文件变更统计。
fn revert_diff(reverted: &Value) -> Value {
    let diff = reverted["revert"]["diff"]
        .as_str()
        .unwrap_or_else(|| panic!("revert diff must be a contract string: {reverted}"));
    serde_json::from_str(diff).unwrap_or_else(|error| {
        panic!("revert diff must carry DiffStats JSON ({error}): {reverted}")
    })
}

/// 真实 HTTP 黑盒：`session.revert` 按契约返回 `Session`（`SessionRevertResponse200`），
/// 回退详情嵌套在会话对象的 `revert` 字段中。
#[tokio::test]
async fn revert_http_response_matches_the_session_contract() {
    let directory = tempfile::tempdir().unwrap();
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
    append(&probe, &session_id, "u1", Message::User, "first").await;
    append(&probe, &session_id, "a1", Message::Assistant, "answer 1").await;
    append(&probe, &session_id, "u2", Message::User, "second").await;
    append(&probe, &session_id, "a2", Message::Assistant, "answer 2").await;

    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v2/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "u2", "operation": "conversation" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    let decoded: SessionRevertResponse200 = serde_json::from_value(reverted.clone())
        .unwrap_or_else(|error| {
            panic!("revert response must decode as Session: {error}: {reverted}")
        });
    assert_eq!(decoded.id, SESSION_ID);
    assert!(
        reverted.get("session").is_none(),
        "revert response must not be a wrapper: {reverted}"
    );
    let revert = decoded.revert.expect("session carries revert details");
    assert_eq!(revert.message_id, "u2");
    assert_eq!(revert.operation.as_deref(), Some("conversation"));
    assert_eq!(
        revert.removed_message_ids,
        Some(vec!["u2".to_owned(), "a2".to_owned()])
    );

    stop_server(stop, server).await;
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
    append(&probe, &session_id, "u1", Message::User, "first").await;
    append(&probe, &session_id, "a1", Message::Assistant, "answer 1").await;
    append(&probe, &session_id, "u2", Message::User, "second").await;
    append(&probe, &session_id, "a2", Message::Assistant, "answer 2").await;

    // 3. 经 HTTP 回退到 u2（conversation 分支：只回退会话视图）。
    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "u2", "operation": "conversation" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    let removed = reverted["revert"]["removedMessageIds"]
        .as_array()
        .expect("revert response carries removedMessageIds");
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
    append(&probe, &session_id, "u3", Message::User, "third").await;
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
    append(&probe, &session_id, "u1", Message::User, "edit note").await;
    let edit_message = Message::Assistant(identified(
        "a1",
        vec![MessageBlock::ToolUse {
            id: context_management_contracts::ToolCallId::new("toolu-1".to_string()),
            name: "Edit".to_string(),
            input: edit_arguments(&file),
        }],
    ));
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
        reverted["revert"]["removedMessageIds"],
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
    append(&probe, &session_id, "u1", Message::User, "edit note").await;
    let edit_message = Message::Assistant(identified(
        "a1",
        vec![MessageBlock::ToolUse {
            id: context_management_contracts::ToolCallId::new("toolu-restart".to_string()),
            name: "Edit".to_string(),
            input: edit_arguments(&file),
        }],
    ));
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

/// 真实 `Write` 工具（生产 prepare/invoke 链路）的一层：返回调用结果。
///
/// 参数与调用 ID 必须和会话视图里那条 `ToolUse` 一致，file-backup 才能把变更挂到该消息上。
async fn invoke_write(
    runtime: &ToolRuntimeService,
    access: &ToolAccessPolicy,
    session: &SessionId,
    call_id: &str,
    file: &std::path::Path,
    content: &str,
) -> Arc<ToolInvocationResult> {
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + DEADLINE,
        "subject".into(),
    );
    request.session_id = Some(session.as_str().into());
    let context = ToolCallContext::new(request, access.clone()).expect("tool call context");
    let call = ToolCall {
        call_id: ToolCallId::from(call_id.to_owned()),
        name: ToolName::new("Write").expect("tool name"),
        arguments: json!({
            "file_path": file.to_string_lossy(),
            "content": content,
        }),
    };
    match runtime.prepare(call, context).await.expect("prepare") {
        ToolPreparation::Ready(prepared) => runtime.invoke(prepared).await.expect("invoke"),
        ToolPreparation::Finished(result) => result,
    }
}

#[path = "../support/diff_approval.rs"]
mod diff_approval;

/// 在真实审批流里执行一次 `Write`：并行发起调用并在拿到待审批请求时回复允许。
async fn run_write_approved(
    address: SocketAddr,
    runtime: &ToolRuntimeService,
    access: &ToolAccessPolicy,
    session: &SessionId,
    call_id: &str,
    file: &std::path::Path,
    content: &str,
) -> Arc<ToolInvocationResult> {
    let runtime = runtime.clone();
    let access = access.clone();
    let session = session.clone();
    let file = file.to_path_buf();
    let content = content.to_owned();
    let call_id_for_call = call_id.to_owned();
    let call = tokio::spawn(async move {
        invoke_write(
            &runtime,
            &access,
            &session,
            &call_id_for_call,
            &file,
            &content,
        )
        .await
    });
    diff_approval::approve_pending(address, call_id, &call).await;
    call.await.expect("tool call task")
}

/// 追加一条任意消息（文本、工具调用、附件都走同一条会话写入路径）。
async fn append_message(probe: &Probe, session_id: &SessionId, message: Message) {
    probe
        .sessions()
        .api
        .append_message(session_id, message, None)
        .await
        .expect("append message");
}

/// 含一条 `ToolUse` 的助手消息：file-backup 按 `tool_use_id` 把文件变更挂到它上面。
fn tool_use_message(id: &str, tool_use_id: &str, file: &std::path::Path) -> Message {
    Message::Assistant(identified(
        id,
        vec![MessageBlock::ToolUse {
            id: context_management_contracts::ToolCallId::new(tool_use_id.to_string()),
            name: "Write".to_string(),
            input: json!({"file_path": file.to_string_lossy()}),
        }],
    ))
}

/// 附件消息：`token_usage` 提供方的一条，不是用户提交的提示。
fn token_usage_attachment(id: &str) -> Message {
    Message::Attachment(AttachmentMessage {
        head: MessageHead {
            id: MessageId(id.to_string()),
            uuid: format!("uuid-{id}"),
            ..MessageHead::new()
        },
        ..AttachmentMessage::text("token_usage", "42")
    })
}

/// 等到至少 `expected` 轮 diff（事件是异步派发的）。
async fn wait_for_turn_count(address: SocketAddr, session_id: &str, expected: usize) -> Value {
    for _ in 0_u32..100_u32 {
        let (status, value) = request(
            address,
            "GET",
            &format!("/api/v1/session/{session_id}/turn-diffs"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{value}");
        if value
            .as_array()
            .is_some_and(|items| items.len() >= expected)
        {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("turn diffs did not reach {expected} before timeout");
}

/// 黑盒：真实 `Write` 创建文件 → 附件消息夹在两轮之间 → 轮次 diff 归属正确 → 回退删除新建文件。
///
/// 全部经真实服务：真实工具运行时 `prepare`/`invoke` 执行 `Write`、真实 `tool.execute.result`
/// 事件落库、真实 HTTP 端点查询与回退、真实 SQLite 与备份目录。
#[tokio::test]
async fn real_write_turns_and_revert_deletes_created_file() {
    let data = tempfile::tempdir().unwrap();
    // 工作区放在进程 cwd 下：`Write` 的写权限来自组合根的 cwd。
    let workspace = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    // 不 canonicalize：Windows 会加上 `\\?\` 前缀，和工具记录的路径形态对不上。
    let workspace = workspace.path().to_path_buf();
    let hello = workspace.join("hello.txt");
    let world = workspace.join("world.txt");

    let mut service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    service
        .mount_plugin(
            PluginId::from("codeagent.revert-context-probe"),
            ProbePlugin,
            Arc::clone(&probe),
        )
        .await
        .unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller(
                AgentId::new("agent"),
                SessionId::from(SESSION_ID),
                Vec::new(),
            )
            .expect("trusted caller"),
        runtime.authority.root_scope(),
        None,
        Default::default(),
    )
    .expect("tool access policy");
    let tool_runtime = Arc::clone(&runtime.service);
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));

    // 会话按 bypass 权限创建：`Write` 不需要审批。
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID, "permission_mode": "bypassPermissions" })),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let session_id = SessionId::from(SESSION_ID);

    // 第一轮：写 hello.txt。
    append(
        &probe,
        &session_id,
        "u1",
        Message::User,
        "写一个 hello 到 hello.txt",
    )
    .await;
    append_message(
        &probe,
        &session_id,
        tool_use_message("a1", "toolu-hello", &hello),
    )
    .await;
    let hello_result = run_write_approved(
        address,
        &tool_runtime,
        &access,
        &session_id,
        "toolu-hello",
        &hello,
        "hello\n",
    )
    .await;
    assert!(
        matches!(hello_result.outcome(), Ok(ToolOutcome::Completed(result)) if !result.is_error),
        "real Write must complete: {hello_result:?}",
    );
    assert_eq!(std::fs::read_to_string(&hello).unwrap(), "hello\n");

    // 两个回合之间插入一条真实附件消息（线上表现为一个空 user 块）。
    append_message(&probe, &session_id, token_usage_attachment("att1")).await;

    // 第二轮：写 world.txt。
    append(
        &probe,
        &session_id,
        "u2",
        Message::User,
        "写一个 world 到 world.txt",
    )
    .await;
    append_message(
        &probe,
        &session_id,
        tool_use_message("a2", "toolu-world", &world),
    )
    .await;
    let world_result = run_write_approved(
        address,
        &tool_runtime,
        &access,
        &session_id,
        "toolu-world",
        &world,
        "world\n",
    )
    .await;
    assert!(
        matches!(world_result.outcome(), Ok(ToolOutcome::Completed(result)) if !result.is_error),
        "real Write must complete: {world_result:?}",
    );
    assert_eq!(std::fs::read_to_string(&world).unwrap(), "world\n");

    // 1. 轮次 diff：附件不是边界，第二轮挂在 u2 上，新建文件记全量新增。
    let turn_diffs = wait_for_turn_count(address, SESSION_ID, 2).await;
    // 只读预览第二轮的回退范围。第一轮的文件不应混入，也不能真正执行回退。
    let (status, preview) = request(
        address,
        "GET",
        &format!("/api/v2/session/{SESSION_ID}/diff?messageID=u2&format=patch"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    let changes = preview.as_array().unwrap();
    assert_eq!(changes.len(), 1, "{preview}");
    assert!(changes[0]["path"].as_str().unwrap().ends_with("world.txt"));
    assert_eq!(changes[0]["status"], "added");
    assert!(changes[0]["patch"].as_str().unwrap().contains("+world"));
    assert_eq!(std::fs::read_to_string(&hello).unwrap(), "hello\n");
    assert_eq!(std::fs::read_to_string(&world).unwrap(), "world\n");
    let turns = turn_diffs.as_array().expect("turn diff array");
    assert_eq!(turns.len(), 2, "附件不额外分轮: {turn_diffs}");
    assert_eq!(turns[0]["messageID"], "u1", "{turn_diffs}");
    assert_eq!(
        turns[0]["userPromptPreview"], "写一个 hello 到 hello.txt",
        "{turn_diffs}"
    );
    assert_eq!(turns[0]["turnIndex"], 1.0, "{turn_diffs}");
    assert_eq!(turns[0]["files"][0]["isNewFile"], true, "{turn_diffs}");
    assert_eq!(turns[0]["files"][0]["linesAdded"], 1.0, "{turn_diffs}");
    assert_eq!(
        turns[1]["messageID"], "u2",
        "第二轮必须挂在用户提示上: {turn_diffs}"
    );
    assert_eq!(turns[1]["turnIndex"], 2.0, "{turn_diffs}");
    assert_eq!(
        turns[1]["userPromptPreview"], "写一个 world 到 world.txt",
        "{turn_diffs}"
    );
    assert_eq!(turns[1]["files"][0]["isNewFile"], true, "{turn_diffs}");
    assert_eq!(turns[1]["files"][0]["linesAdded"], 1.0, "{turn_diffs}");
    assert_eq!(
        turns[1]["files"][0]["hunks"]
            .as_array()
            .map(Vec::len)
            .unwrap_or_default(),
        1,
        "{turn_diffs}"
    );

    // 2. 回退到 u2（只回代码）：world.txt 被删除，hello.txt 不受影响。
    let (status, reverted) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "u2", "operation": "code" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    assert!(!world.exists(), "回退删除新建文件: {reverted}");
    assert_eq!(
        std::fs::read_to_string(&hello).unwrap(),
        "hello\n",
        "另一个文件不受影响: {reverted}"
    );
    assert_eq!(
        revert_diff(&reverted)["filesChanged"],
        json!([world.to_string_lossy()]),
        "{reverted}"
    );
    assert_eq!(revert_diff(&reverted)["deletions"], 1.0, "{reverted}");

    // 备份文件：已回退记录的备份被删掉，另一轮的备份仍在。
    let backup_dir = data
        .path()
        .join(".cac")
        .join("file_backups")
        .join(SESSION_ID);
    let backups: Vec<String> = std::fs::read_dir(&backup_dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(backups.len(), 1, "已回退的备份被释放: {backups:?}");

    // 2b. `code` 只回文件：会话消息仍然在（不截断、不写回退边界）。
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
    assert_eq!(decoded.data.len(), 5, "code 回退不截断会话: {messages}");

    // 3. 回退后用户又写了同名文件：重复的回退请求不能删掉用户的新文件。
    std::fs::write(&world, "user content\n").unwrap();
    let (status, reverted_again) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "u2", "operation": "code" })),
    )
    .await;
    assert_eq!(status, 200, "重复回退幂等返回: {reverted_again}");
    assert!(
        reverted_again["revert"].get("diff").is_none(),
        "已回退的变更不再产生 diff: {reverted_again}"
    );
    assert!(
        reverted_again["revert"]["removedMessageIds"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "code 回退不报告被移除消息: {reverted_again}"
    );
    assert_eq!(
        std::fs::read_to_string(&world).unwrap(),
        "user content\n",
        "重复回退不能动文件: {reverted_again}"
    );

    // 4. 已回退的变更不再出现在轮次 diff，只剩第一轮。
    let (status, remaining) = request(
        address,
        "GET",
        &format!("/api/v1/session/{SESSION_ID}/turn-diffs"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{remaining}");
    assert_eq!(
        remaining[0]["messageID"], "u1",
        "已回退轮次从 diff 消失: {remaining}"
    );
    assert_eq!(
        remaining.as_array().map(Vec::len).unwrap_or_default(),
        1,
        "{remaining}"
    );

    // 5. 回退到第一轮的 u1：hello.txt 同样被删除，用户重建的 world.txt 不受影响。
    let (status, reverted_both) = request(
        address,
        "POST",
        &format!("/api/v1/session/{SESSION_ID}/revert"),
        Some(json!({ "messageID": "u1", "operation": "both" })),
    )
    .await;
    assert_eq!(status, 200, "{reverted_both}");
    assert!(!hello.exists(), "回退删除第一个新建文件: {reverted_both}");
    assert_eq!(
        revert_diff(&reverted_both)["filesChanged"],
        json!([hello.to_string_lossy()]),
        "{reverted_both}"
    );
    assert_eq!(
        std::fs::read_to_string(&world).unwrap(),
        "user content\n",
        "已回退变更不会二次动文件: {reverted_both}"
    );

    stop_server(stop, server).await;
}
