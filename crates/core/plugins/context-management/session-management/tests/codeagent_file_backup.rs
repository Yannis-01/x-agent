//! `file-backup` 的集成测试：`PostToolUse` 跟踪、SQLite 文件历史、`{hash}@v{n}` 备份、回退与查询。
//!
//! 全部用例直接用业务实例（[`FileBackup`]）加测试内的假 `SessionHistoryApi`，不依赖 session-history
//! 的业务实现；会话视图用 `tests/support` 的内存 `FakeSession`，备份目录与数据库用 `tempfile`
//! 隔离。读取进程级环境变量的用例必须持有 `env_lock` 串行执行。

#[path = "support/mod.rs"]
mod support;

use context_management_contracts::session::MessageExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::file_backup::{
    FileBackup, FileBackupConfig, FileBackupEvents, FileHistoryStore, NoopFileBackupEvents,
    content_hash, file_history_enabled, parse_changes,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::file_backup::{
    FILE_BACKUP_SERVICE_KEY, FileBackupApi, FileEffectPayload, FileHistoryError,
};
use context_management_contracts::session::service::{SessionHistoryService, SessionService};
use context_management_contracts::session::session_history::{
    BackupService, CheckpointCtx, EffectRange, EffectRollbackReport, HistoryError,
    ReversibleEffect, SessionHistoryApi,
};
use context_management_contracts::session::{Message, MessageBlock, MessageId};
use core_contracts::{AgentId, SessionId};
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use tool_execution_contracts::{
    ToolAuthority, ToolCall, ToolExecutionState, ToolFileEdit, ToolInvocationResult, ToolName,
    ToolOutcome, ToolResult,
};

/// 测试用会话 ID（UUID 形状：备份目录与 HTTP 端点都按它定位）。
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
/// 第一条工具调用所在 assistant 消息的 uuid。
const TOOL_MESSAGE_UUID: &str = "11111111-1111-4111-8111-111111111111";

/// 记录 `record_effect` / `register_backup_service` 调用的假 session-history 注册表。
#[derive(Clone, Default)]
struct FakeSessionHistory {
    recorded: Arc<Mutex<Vec<(SessionId, ReversibleEffect)>>>,
    registered: Arc<Mutex<Vec<String>>>,
}

impl FakeSessionHistory {
    /// 已登记的变更（会话 ID + 载荷），按登记顺序。
    fn effects(&self) -> Vec<(SessionId, ReversibleEffect)> {
        self.recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl SessionHistoryApi for FakeSessionHistory {
    fn record_effect<'a>(
        &'a self,
        session_id: &'a SessionId,
        _message_id: MessageId,
        effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async move {
            self.recorded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((session_id.clone(), effect));
            Ok(())
        })
    }

    fn register_backup_service(&self, service: Box<dyn BackupService>) -> Result<(), HistoryError> {
        self.registered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(service.service_key().to_string());
        Ok(())
    }

    fn get_effects(
        &self,
        _session_id: &SessionId,
        _range: EffectRange,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        Ok(self
            .effects()
            .into_iter()
            .map(|(_, effect)| effect)
            .collect())
    }

    fn revert_effects<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _from: MessageId,
        _to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>> {
        Box::pin(async { Ok(EffectRollbackReport::default()) })
    }

    fn record_checkpoint<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _reason: &'a str,
        _label: Option<&'a str>,
        _cut_message_id: Option<MessageId>,
        _step_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async { Ok(()) })
    }
}

/// 记录 `history_updated` 调用的假事件端口，用于断言发布时机。
#[derive(Clone, Default)]
struct RecordingEvents {
    published: Arc<Mutex<Vec<SessionId>>>,
}

impl RecordingEvents {
    /// 已发布的会话 ID（按发布顺序）。
    fn published(&self) -> Vec<SessionId> {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl FileBackupEvents for RecordingEvents {
    fn history_updated(&self, session_id: &SessionId) {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(session_id.clone());
    }
}

/// 测试夹具：临时目录 + SQLite + 假会话视图 + 假 session-history + 业务实例。
struct Fixture {
    backup: FileBackup,
    store: FileHistoryStore,
    history: FakeSessionHistory,
    root: PathBuf,
    session: SessionId,
    _temp: tempfile::TempDir,
}

impl Fixture {
    /// 用给定的会话消息视图装配业务实例（会话已登记到假会话服务）。
    fn new(messages: Vec<Message>) -> Self {
        Self::with_events(messages, Arc::new(NoopFileBackupEvents))
    }

    /// 装配一个**未登记**会话的实例：会话服务按「不存在」回答，用于验证写路径的存在性闸门。
    fn new_unregistered(messages: Vec<Message>) -> Self {
        Self::build(messages, Arc::new(NoopFileBackupEvents), false)
    }

    /// 装配时注入自定义事件端口（用于断言 `file-history/updated` 的发布时机）。
    fn with_events(messages: Vec<Message>, events: Arc<dyn FileBackupEvents>) -> Self {
        Self::build(messages, events, true)
    }

    /// 装配实现：`register` 为假时不给会话服务登记该会话。
    fn build(
        messages: Vec<Message>,
        events: Arc<dyn FileBackupEvents>,
        register: bool,
    ) -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let store =
            FileHistoryStore::open(&temp.path().join("file-history.db")).expect("open store");
        let fake = Arc::new(support::FakeSession::new());
        let session = SessionId::from(SESSION);
        if register {
            fake.register(&session);
        }
        fake.set_messages(messages);
        let session_service = Arc::new(SessionService {
            api: Box::new((*fake).clone()),
        });
        let history = FakeSessionHistory::default();
        let history_service = Arc::new(SessionHistoryService {
            api: Box::new(history.clone()),
        });
        let root = temp.path().join("file-history");
        let backup = FileBackup::new(store.clone(), session_service, history_service, events)
            .with_backup_root(root.clone());
        Self {
            backup,
            store,
            history,
            root,
            session,
            _temp: temp,
        }
    }

    /// 会话备份目录。
    fn session_dir(&self) -> PathBuf {
        self.root.join(self.session.as_str())
    }

    /// 目录里的文件列表（升序），用于断言备份落盘。
    fn backup_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.session_dir())
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// 已登记变更的载荷（按登记顺序）。
    fn payloads(&self) -> Vec<FileEffectPayload> {
        self.history
            .effects()
            .iter()
            .map(|(_, effect)| {
                serde_json::from_value(effect.payload.clone())
                    .expect("file effect payload must deserialize")
            })
            .collect()
    }

    /// 当前会话的未回退记录。
    fn rows(
        &self,
    ) -> Vec<codeagent_plugin_session_management::codeagent::file_backup::StoredChange> {
        self.store
            .changes_for_session(self.session.as_str())
            .expect("read changes")
    }
}

/// 写入文件内容。
fn write(path: &Path, content: &str) {
    std::fs::write(path, content).expect("write test file");
}

/// 读取文件内容（UTF-8）。
fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read test file")
}

/// 处于「启用」状态的判定链前置：清掉可能影响判定的开关。
fn clear_switches() {
    // SAFETY: 调用方持有 env_lock，环境变量的读写在本进程内串行。
    unsafe {
        std::env::remove_var("CODEAGENT3_DISABLE_FILE_CHECKPOINTING");
        std::env::remove_var("CODEAGENT3_ENABLE_SDK_FILE_CHECKPOINTING");
        std::env::remove_var("ACP_PERMISSION_MODE");
    }
}

/// 恢复开关的守卫：用例结束时清掉本用例设置的文件检查点开关。
struct SwitchGuard;

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        // SAFETY: 用例结束前一直持有 env_lock。
        unsafe {
            std::env::remove_var("CODEAGENT3_DISABLE_FILE_CHECKPOINTING");
        }
    }
}

/// 数据库路径环境变量的恢复守卫。
struct DbEnvGuard;

impl Drop for DbEnvGuard {
    fn drop(&mut self) {
        // SAFETY: 用例结束前一直持有 env_lock。
        unsafe {
            std::env::remove_var("CODEAGENT3_FILE_HISTORY_DB");
        }
    }
}

/// 含一条工具调用的 assistant 消息；`uuid` 与 `timestamp` 固定，便于断言落库字段。
fn tool_message(id: &str, tool_use_id: &str, tool_name: &str) -> Message {
    let mut message = support::message(
        id,
        Message::Assistant,
        vec![MessageBlock::ToolUse {
            id: ToolCallId::new(tool_use_id.to_string()),
            name: tool_name.to_string(),
            input: serde_json::json!({"file_path": "note.txt"}),
        }],
    );
    {
        let head = message.head_mut();
        head.uuid = TOOL_MESSAGE_UUID.to_string();
        head.timestamp = "2026-12-01T00:00:01.000Z".to_string();
    }
    message
}

/// 含一条 user 提示的消息（时间戳固定，供轮次摘要断言）。
fn user_message(id: &str, text: &str, timestamp: &str) -> Message {
    let mut message = support::user_message(id, text);
    message.head_mut().timestamp = timestamp.to_string();
    message
}

/// 一轮会话：user 提示 + 含工具调用的 assistant 消息。
fn single_turn_messages(tool_use_id: &str) -> Vec<Message> {
    vec![
        user_message(
            "m1",
            "please edit the note file 你好",
            "2026-12-01T00:00:00.000Z",
        ),
        tool_message("m2", tool_use_id, "Edit"),
    ]
}

/// 两轮会话：两轮各一条工具调用。
fn two_turn_messages() -> Vec<Message> {
    vec![
        user_message("m1", "first turn", "2026-12-01T00:00:00.000Z"),
        tool_message("m2", "toolu_1", "Edit"),
        user_message("m3", "second turn", "2026-12-01T00:01:00.000Z"),
        tool_message("m4", "toolu_2", "Edit"),
    ]
}

/// 构造一条 `PostToolUse` 请求。
fn post_tool_use(
    session: &SessionId,
    tool_name: &str,
    tool_use_id: &str,
    tool_input: serde_json::Value,
) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "PostToolUse".to_string(),
        cwd: PathBuf::from("."),
        session_id: session.as_str().to_string(),
        input: serde_json::json!({
            "tool_name": tool_name,
            "tool_use_id": tool_use_id,
            "tool_input": tool_input,
            "agent_id": "agent-test",
        }),
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(5),
        non_interactive: false,
    }
}

/// `Edit` 的反向替换参数：编辑前 `old_string` 被替换成 `new_string`。
fn edit_input(file: &Path, old_string: &str, new_string: &str) -> serde_json::Value {
    serde_json::json!({
        "file_path": file.to_string_lossy(),
        "old_string": old_string,
        "new_string": new_string,
        "replace_all": false,
    })
}

/// `Write` 的工具参数（只有新内容）。
fn write_input(file: &Path, content: &str) -> serde_json::Value {
    serde_json::json!({
        "file_path": file.to_string_lossy(),
        "content": content,
        "overwrite": true,
    })
}

/// 一条 `token_usage` 附件消息：不计入轮次，轮次只认真实的用户提示。
fn attachment_message(id: &str, payload: serde_json::Value, timestamp: &str) -> Message {
    let mut message = support::attachment_message("token_usage", payload);
    if let Message::Attachment(body) = &mut message {
        body.head.id = MessageId(id.to_string());
        body.head.timestamp = timestamp.to_string();
    }
    message
}

/// 构造一条 `tool.execute.result`：`Write` / `Edit` 的真实结果，带结构化输出与工具上报的
/// 文件变更。运行时只给成功的调用附加上报内容，这里保持同样的口径。
fn tool_result(
    session: &SessionId,
    tool_name: &str,
    tool_use_id: &str,
    arguments: serde_json::Value,
    structured: serde_json::Value,
) -> ToolInvocationResult {
    let caller = ToolAuthority::default()
        .caller(AgentId::new("agent-test"), session.clone(), Vec::new())
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: core_contracts::ToolCallId::new(tool_use_id),
        name: ToolName::new(tool_name).expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let path = arguments
        .get("file_path")
        .and_then(serde_json::Value::as_str)
        .expect("tool argument file_path");
    let created = structured
        .get("created")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let edit = if created {
        ToolFileEdit::Created {
            path: path.to_owned(),
        }
    } else {
        ToolFileEdit::Changed {
            path: path.to_owned(),
        }
    };
    ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(arguments)),
        None,
        Ok(ToolOutcome::Completed(ToolResult {
            content: format!("{tool_name} done"),
            structured: Some(structured),
            truncated: false,
            is_error: false,
        })),
        ToolExecutionState::Returned,
    )
    .with_file_edits(vec![edit])
}

/// `Write` 创建文件时工具给出的结构化输出。
fn write_created_output(path: &Path, after: &str) -> serde_json::Value {
    serde_json::json!({
        "diff": {"path": path.to_string_lossy(), "before": null, "after": after, "create": true},
        "committed": true,
        "created": true,
        "version_known": false,
        "truncated": false,
        "error": null,
    })
}

/// `Write` 覆盖已有文件时工具给出的结构化输出。
fn write_overwrote_output(path: &Path, before: &str, after: &str) -> serde_json::Value {
    serde_json::json!({
        "diff": {"path": path.to_string_lossy(), "before": before, "after": after, "create": false},
        "committed": true,
        "created": false,
        "version_known": true,
        "truncated": false,
        "error": null,
    })
}

/// 构造一个检查点上下文。
fn checkpoint_ctx(message_id: &str) -> CheckpointCtx {
    CheckpointCtx {
        message_id: MessageId(message_id.to_string()),
        reason: "user_message".to_string(),
        label: None,
        cut_message_id: None,
        step_id: Some("step-1".to_string()),
    }
}

/// `Edit` 的 PostToolUse：写一行记录、备份内容＝编辑前内容、`changes` 有增删、effect 带 record_id。
#[test]
fn edit_post_tool_use_records_change_with_backup_and_effect() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    // 编辑后内容：`beta` 已被替换成 `gamma`。
    write(&file, "alpha\ngamma\n");

    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("post tool use");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 1, "每次编辑写一行记录");
    let row = &rows[0];
    assert_eq!(row.session_id, SESSION);
    assert_eq!(row.message_id, "m2", "定位到含该工具调用的消息");
    assert_eq!(row.uuid, TOOL_MESSAGE_UUID);
    assert_eq!(row.message_index, 1, "消息下标用于分轮");
    assert_eq!(row.version, 1, "首次记录版本为 1");
    assert!(!row.reverted);
    assert_eq!(
        row.backup_file_name,
        format!("{}@v1", content_hash(b"alpha\nbeta\n")),
        "备份名＝编辑前内容 hash + 版本"
    );
    assert_eq!(
        read(&fixture.session_dir().join(&row.backup_file_name)),
        "alpha\nbeta\n",
        "备份内容＝编辑前内容"
    );
    assert_eq!(fixture.backup_names(), vec![row.backup_file_name.clone()]);

    let changes = parse_changes(&row.changes);
    assert_eq!(
        (changes.insertions, changes.deletions),
        (1, 1),
        "beta→gamma 一增一删"
    );
    assert_eq!(changes.hunks.len(), 1);
    assert_eq!(changes.hunks[0].lines, vec![" alpha", "-beta", "+gamma"]);

    let effects = fixture.history.effects();
    assert_eq!(effects.len(), 1, "每次编辑登记一条可逆变更");
    let (effect_session, effect) = &effects[0];
    assert_eq!(effect_session, &fixture.session);
    assert_eq!(effect.service_key, FILE_BACKUP_SERVICE_KEY);
    assert_eq!(effect.description, "回滚文件");
    assert_eq!(effect.message_id, MessageId("m2".to_string()));
    assert!(!effect.recorded_at.is_empty());
    let payload = &fixture.payloads()[0];
    assert_eq!(payload.file_path, file);
    assert_eq!(payload.backup_file_name, row.backup_file_name);
    assert_eq!(payload.record_id, Some(row.id), "载荷带 SQLite 主键");

    let files = fixture
        .store
        .files_for_session(SESSION)
        .expect("read history rows");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_path, file);
    assert!(files[0].last_read_at > 0, "写入刷新读取时刻");
}

/// `Write` 的 PostToolUse：旧内容取该文件最近一次备份；没有历史时退化为当前内容。
#[test]
fn write_post_tool_use_reuses_previous_backup_as_old_content() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("edit post tool use");

    // Write 整体覆盖：旧内容只能取上一条记录的备份（alpha\nbeta\n）。
    write(&file, "delta\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Write",
        "toolu_2",
        write_input(&file, "delta\n"),
    )))
    .expect("write post tool use");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 2);
    let second = &rows[1];
    assert_eq!(second.version, 2, "同一文件逐次升版");
    assert_eq!(
        second.backup_file_name,
        format!("{}@v2", content_hash(b"alpha\nbeta\n")),
        "Write 的旧内容取上一条备份"
    );
    assert_eq!(
        read(&fixture.session_dir().join(&second.backup_file_name)),
        "alpha\nbeta\n"
    );
    let changes = parse_changes(&second.changes);
    assert_eq!(
        (changes.insertions, changes.deletions),
        (1, 2),
        "alpha\nbeta\n → delta\n：一增两删"
    );
    assert_eq!(fixture.payloads().len(), 2);
}

/// 同一工具调用重复到达（两条事件来源先后触发）：只写一行、只登记一条变更、不升版。
#[test]
fn duplicate_tool_use_is_recorded_once() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");

    for _ in 0..2 {
        futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
            &fixture.session,
            "Edit",
            "toolu_1",
            edit_input(&file, "beta", "gamma"),
        )))
        .expect("post tool use");
    }

    assert_eq!(fixture.rows().len(), 1, "同一 (session, tool_use) 只落一行");
    assert_eq!(fixture.rows()[0].version, 1, "重复事件不升版");
    assert_eq!(fixture.history.effects().len(), 1, "重复事件不重复登记变更");
    assert_eq!(fixture.backup_names().len(), 1, "重复事件不写额外备份");

    // 同一会话的另一次工具调用仍然照常记录。
    write(&file, "alpha\ndelta\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_2",
        edit_input(&file, "gamma", "delta"),
    )))
    .expect("second tool call");
    assert_eq!(fixture.rows().len(), 2);
    assert_eq!(fixture.rows()[1].version, 2, "新工具调用照常升版");
}

/// `Write` 首次编辑（无历史备份）：旧内容退化为当前内容，`changes` 为空结构。
#[test]
fn write_without_prior_backup_falls_back_to_current_content() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "fresh\n");

    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Write",
        "toolu_1",
        write_input(&file, "fresh\n"),
    )))
    .expect("write post tool use");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].version, 1);
    assert!(!rows[0].created, "没有镜像时无法判定新建，按非新建处理");
    let changes = parse_changes(&rows[0].changes);
    assert_eq!((changes.insertions, changes.deletions), (0, 0));
    assert!(changes.hunks.is_empty(), "无变化也写空 hunks");
}

/// 非 `Edit`/`Write` 工具与非 `PostToolUse` 事件都不建立记录。
#[test]
fn other_tools_and_events_are_ignored() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\n");

    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Bash",
        "toolu_1",
        serde_json::json!({"command": "ls"}),
    )))
    .expect("bash is ignored");
    let mut request = post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "a", "b"),
    );
    request.hook_name = "PreToolUse".to_string();
    futures_executor::block_on(fixture.backup.on_post_tool_use(request)).expect("other event");

    assert!(fixture.rows().is_empty(), "不建立记录");
    assert!(fixture.history.effects().is_empty(), "不登记变更");
    assert!(fixture.backup_names().is_empty(), "不写备份");
}

/// 回退：直接全量写回备份内容；成功后释放备份文件与记录，重复回退幂等跳过。
#[test]
fn rollback_restores_full_content_and_releases_backup() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("edit post tool use");
    let record_id = fixture.rows()[0].id;
    let backup_path = fixture
        .session_dir()
        .join(&fixture.rows()[0].backup_file_name);
    assert!(backup_path.exists(), "编辑后备份文件在盘上");

    let effects = fixture
        .backup
        .effects_in_range(&fixture.session, &MessageId("m2".to_string()), None)
        .expect("effects in range");
    assert_eq!(effects.len(), 1);
    let effect = &effects[0];

    // 场景一：文件已被外部改动（含工具之外的内容）。
    write(&file, "tampered\n");
    let report = fixture
        .backup
        .rollback(&fixture.session, effect)
        .expect("rollback rewrites the backup content");
    assert_eq!(report.rolled_back, 1);
    assert_eq!(report.skipped, 0);
    assert_eq!(read(&file), "alpha\nbeta\n", "全量写回备份内容");
    let stats = report.diff_stats.expect("diff stats");
    assert_eq!(stats.files_changed, vec![file.clone()]);
    assert_eq!(
        (stats.insertions, stats.deletions),
        (1, 1),
        "diff 从 changes 列解析"
    );
    assert!(!backup_path.exists(), "回退成功后备份文件删除");
    assert!(
        fixture
            .store
            .record(record_id)
            .expect("read record")
            .expect("record exists")
            .reverted,
        "记录行保留并标记 reverted（重复回退的判据）"
    );
    assert!(
        fixture.rows().is_empty(),
        "已回退记录不再出现在未回退查询里"
    );

    // 场景二：同一变更再次回退：幂等跳过，不碰回退后用户又改过的文件。
    write(&file, "user edit after revert\n");
    let report = fixture
        .backup
        .rollback(&fixture.session, effect)
        .expect("second rollback is a no-op");
    assert_eq!((report.rolled_back, report.skipped), (0, 1), "重复回退跳过");
    assert_eq!(
        read(&file),
        "user edit after revert\n",
        "重复回退不能覆盖回退后的文件"
    );
}

/// 回退：目标父目录不存在时先创建；未回退记录的备份文件缺失才返回 I/O 错误。
#[test]
fn rollback_creates_missing_parent_and_reports_missing_backup() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let directory = fixture._temp.path().join("nested").join("deeper");
    std::fs::create_dir_all(&directory).expect("create directory");
    let file = directory.join("note.txt");
    write(&file, "alpha\ngamma\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("edit post tool use");
    let effects = fixture
        .backup
        .effects_in_range(&fixture.session, &MessageId("m2".to_string()), None)
        .expect("effects in range");
    let effect = effects.into_iter().next().expect("one effect");

    // 父目录整段删掉后回退：create_dir_all 重建目录。
    std::fs::remove_dir_all(fixture._temp.path().join("nested")).expect("remove directory");
    fixture
        .backup
        .rollback(&fixture.session, &effect)
        .expect("rollback recreates the parent directory");
    assert_eq!(read(&file), "alpha\nbeta\n");

    // 另起一条未回退记录，把它的备份文件删掉：只有这一种情况按 I/O 失败上报。
    let other = fixture._temp.path().join("other.txt");
    write(&other, "one\nTHREE\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_2",
        edit_input(&other, "two", "THREE"),
    )))
    .expect("second edit post tool use");
    let second_backup = fixture
        .payloads()
        .last()
        .expect("second payload")
        .backup_file_name
        .clone();
    let backup_path = fixture.session_dir().join(&second_backup);
    std::fs::remove_file(&backup_path).expect("remove backup");
    let second_effect = fixture
        .backup
        .effects_in_range(&fixture.session, &MessageId("m2".to_string()), None)
        .expect("effects in range")
        .into_iter()
        .find(|candidate| {
            serde_json::from_value::<FileEffectPayload>(candidate.payload.clone())
                .is_ok_and(|payload| payload.file_path == other)
        })
        .expect("second effect");
    let error = fixture
        .backup
        .rollback(&fixture.session, &second_effect)
        .expect_err("missing backup file");
    assert!(matches!(error, HistoryError::Io(_)));
}

/// `Write` 创建文件：工具结构化结果给出 `created`，diff 记全量新增，回退时删除文件。
#[test]
fn write_create_records_created_and_rollback_deletes_file() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("hello.txt");
    write(&file, "hello\n");
    let result = tool_result(
        &fixture.session,
        "Write",
        "toolu_1",
        serde_json::json!({"file_path": file.to_string_lossy(), "content": "hello\n"}),
        write_created_output(&file, "hello\n"),
    );
    futures_executor::block_on(fixture.backup.on_tool_result(&result)).expect("tool result");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(row.created, "工具结果标了 created");
    let changes = parse_changes(&row.changes);
    assert_eq!(
        (changes.insertions, changes.deletions),
        (1, 0),
        "新建文件记全量新增"
    );
    assert_eq!(changes.hunks.len(), 1, "新建文件有 hunk");
    assert_eq!(
        read(&fixture.session_dir().join(&row.backup_file_name)),
        "",
        "备份内容＝空（编辑前文件不存在）"
    );
    assert!(fixture.payloads()[0].created, "effect 载荷带 created");

    let effect = fixture
        .backup
        .effects_in_range(&fixture.session, &MessageId("m2".to_string()), None)
        .expect("effects in range")
        .into_iter()
        .next()
        .expect("one effect");
    let report = fixture
        .backup
        .rollback(&fixture.session, &effect)
        .expect("rollback deletes the created file");
    assert_eq!(report.rolled_back, 1);
    assert!(!file.exists(), "回退删除新建文件");
    let stats = report.diff_stats.expect("diff stats");
    assert_eq!(stats.files_changed, vec![file.clone()]);
    assert_eq!(stats.deletions, 1, "删除行数＝建文件时的内容行数");
    assert!(
        !fixture.session_dir().join(&row.backup_file_name).exists(),
        "回退成功后备份文件删除"
    );
    assert!(
        fixture
            .store
            .record(row.id)
            .expect("read record")
            .expect("record exists")
            .reverted,
        "记录行保留并标记 reverted"
    );

    // 再次回退同一变更：幂等跳过，不报错也不做第二次删除动作。
    let report = fixture
        .backup
        .rollback(&fixture.session, &effect)
        .expect("second rollback is a no-op");
    assert_eq!((report.rolled_back, report.skipped), (0, 1));
}

/// `Write` 覆盖已有文件：编辑前内容取工具结构化镜像，回退写回原内容而不是当前内容。
#[test]
fn write_overwrite_uses_structured_pre_image() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "new\n");
    let result = tool_result(
        &fixture.session,
        "Write",
        "toolu_1",
        serde_json::json!({"file_path": file.to_string_lossy(), "content": "new\n", "overwrite": true}),
        write_overwrote_output(&file, "old\n", "new\n"),
    );
    futures_executor::block_on(fixture.backup.on_tool_result(&result)).expect("tool result");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].created, "覆盖已有文件不是新建");
    assert_eq!(
        read(&fixture.session_dir().join(&rows[0].backup_file_name)),
        "old\n",
        "备份内容＝工具镜像里的编辑前内容"
    );
    let changes = parse_changes(&rows[0].changes);
    assert_eq!((changes.insertions, changes.deletions), (1, 1));

    let effect = fixture
        .backup
        .effects_in_range(&fixture.session, &MessageId("m2".to_string()), None)
        .expect("effects in range")
        .into_iter()
        .next()
        .expect("one effect");
    fixture
        .backup
        .rollback(&fixture.session, &effect)
        .expect("rollback restores the pre-image");
    assert_eq!(read(&file), "old\n", "回退恢复工具镜像里的编辑前内容");
}

/// 轮次 diff：附件消息（user 侧、`parts` 为空）与工具结果都不作为轮次边界。
#[test]
fn turn_diffs_skips_attachment_and_tool_messages() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let edited = PathBuf::from("edited.txt");
    let created = PathBuf::from("created.txt");
    let messages = vec![
        user_message("m1", "first turn", "2026-12-01T00:00:00.000Z"),
        tool_message("m2", "toolu_1", "Edit"),
        attachment_message(
            "a1",
            serde_json::json!({"type": "token_usage", "content": "42"}),
            "2026-12-01T00:00:02.000Z",
        ),
        user_message("m3", "second turn", "2026-12-01T00:01:00.000Z"),
        attachment_message(
            "a2",
            serde_json::json!({"type": "token_usage", "content": "42"}),
            "2026-12-01T00:01:01.000Z",
        ),
        tool_message("m5", "toolu_2", "Write"),
    ];
    let fixture = Fixture::new(messages);
    let edited_path = fixture._temp.path().join(&edited);
    let created_path = fixture._temp.path().join(&created);
    write(&edited_path, "one\nTWO\n");
    write(&created_path, "world\n");

    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&edited_path, "two", "TWO"),
    )))
    .expect("first edit");
    let result = tool_result(
        &fixture.session,
        "Write",
        "toolu_2",
        serde_json::json!({"file_path": created_path.to_string_lossy(), "content": "world\n"}),
        write_created_output(&created_path, "world\n"),
    );
    futures_executor::block_on(fixture.backup.on_tool_result(&result)).expect("second write");

    let turns = fixture
        .backup
        .get_turn_diffs(&fixture.session)
        .expect("turn diffs");
    assert_eq!(turns.len(), 2, "附件消息不额外分轮");
    assert_eq!(turns[0].summary.turn_index, 0);
    assert_eq!(turns[0].summary.message_id, MessageId("m1".to_string()));
    assert_eq!(turns[0].summary.user_prompt_preview, "first turn");
    assert_eq!(turns[0].files[0].file_path, edited_path);

    // 关键回归：第二个文件挂在「second turn」上，而不是挂在附件消息 a2 上。
    let second = &turns[1];
    assert_eq!(second.summary.turn_index, 1, "轮次序号按真实提示计数");
    assert_eq!(second.summary.message_id, MessageId("m3".to_string()));
    assert_eq!(second.summary.user_prompt_preview, "second turn");
    assert_eq!(second.files.len(), 1);
    assert_eq!(second.files[0].file_path, created_path);
    assert!(second.files[0].is_new_file);
    assert_eq!(second.files[0].insertions, 1);
}

/// `effects_in_range`：按消息区间（含两端）返回未回退记录，会话或消息缺失时返回空列表。
#[test]
fn effects_in_range_maps_message_range() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(two_turn_messages());
    let first = fixture._temp.path().join("first.txt");
    let second = fixture._temp.path().join("second.txt");
    write(&first, "one\nTWO\n");
    write(&second, "three\nFOUR\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&first, "two", "TWO"),
    )))
    .expect("first edit");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_2",
        edit_input(&second, "four", "FOUR"),
    )))
    .expect("second edit");

    let paths = |effects: Vec<ReversibleEffect>| -> Vec<PathBuf> {
        effects
            .into_iter()
            .map(|effect| {
                serde_json::from_value::<FileEffectPayload>(effect.payload)
                    .expect("payload")
                    .file_path
            })
            .collect()
    };
    assert_eq!(
        paths(
            fixture
                .backup
                .effects_in_range(
                    &fixture.session,
                    &MessageId("m1".to_string()),
                    Some(&MessageId("m2".to_string())),
                )
                .expect("first range")
        ),
        vec![first.clone()],
        "第一轮只含第一条记录"
    );
    assert_eq!(
        paths(
            fixture
                .backup
                .effects_in_range(&fixture.session, &MessageId("m3".to_string()), None)
                .expect("second range")
        ),
        vec![second.clone()],
        "第二轮只含第二条记录"
    );
    assert_eq!(
        paths(
            fixture
                .backup
                .effects_in_range(&fixture.session, &MessageId("m1".to_string()), None)
                .expect("whole session")
        ),
        vec![first, second],
        "整段返回两条且按消息顺序"
    );
    assert!(
        fixture
            .backup
            .effects_in_range(
                &SessionId::from("ffffffff-ffff-4fff-8fff-ffffffffffff"),
                &MessageId("m1".to_string()),
                None,
            )
            .expect("unknown session")
            .is_empty(),
        "会话缺失返回空列表"
    );
    assert!(
        fixture
            .backup
            .effects_in_range(&fixture.session, &MessageId("missing".to_string()), None)
            .expect("unknown message")
            .is_empty(),
        "消息缺失返回空列表"
    );
}

/// 文件列表查询：按最近读取时间降序、路径升序，大小取当前文件 metadata（缺失记 0）。
#[test]
fn get_session_files_orders_by_last_read() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let first = fixture._temp.path().join("first.txt");
    let second = fixture._temp.path().join("second.txt");
    write(&first, "first\n");
    write(&second, "second input\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&first, "one", "first"),
    )))
    .expect("first edit");
    // 读取时刻为毫秒，等一个 tick 保证两次读取时间不同。
    std::thread::sleep(Duration::from_millis(3));
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_2",
        edit_input(&second, "two", "second"),
    )))
    .expect("second edit");

    let files = fixture
        .backup
        .get_session_files(&fixture.session)
        .expect("session files");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].file_path, second, "最近读取的排在前面");
    assert_eq!(files[1].file_path, first);
    assert_eq!(files[0].size, "second input\n".len() as u64);
    assert!(files[0].last_read_at >= files[1].last_read_at);

    std::fs::remove_file(&second).expect("remove tracked file");
    let files = fixture
        .backup
        .get_session_files(&fixture.session)
        .expect("session files");
    assert_eq!(files[0].size, 0, "文件缺失时大小记 0");
}

/// 轮次 diff：按 user 消息分轮，只统计落在该轮消息区间内的记录。
#[test]
fn get_turn_diffs_groups_by_user_message() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(two_turn_messages());
    let first = fixture._temp.path().join("first.txt");
    let second = fixture._temp.path().join("second.txt");
    write(&first, "one\nTWO\n");
    write(&second, "three\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&first, "two", "TWO"),
    )))
    .expect("first edit");
    // 第二轮的新建文件走真实工具结果：`created` 才能标出新文件。
    let created = tool_result(
        &fixture.session,
        "Write",
        "toolu_2",
        serde_json::json!({"file_path": second.to_string_lossy(), "content": "three\n"}),
        write_created_output(&second, "three\n"),
    );
    futures_executor::block_on(fixture.backup.on_tool_result(&created)).expect("second write");

    let turns = fixture
        .backup
        .get_turn_diffs(&fixture.session)
        .expect("turn diffs");
    assert_eq!(turns.len(), 2, "两条 user 消息分两轮");
    let first_turn = &turns[0];
    assert_eq!(first_turn.summary.turn_index, 0);
    assert_eq!(first_turn.summary.message_id, MessageId("m1".to_string()));
    assert_eq!(first_turn.summary.user_prompt_preview, "first turn");
    assert_eq!(first_turn.summary.timestamp, "2026-12-01T00:00:00.000Z");
    assert_eq!(first_turn.summary.stats.files_changed, vec![first.clone()]);
    assert_eq!(
        (
            first_turn.summary.stats.insertions,
            first_turn.summary.stats.deletions
        ),
        (1, 1)
    );
    assert_eq!(first_turn.files.len(), 1);
    let file = &first_turn.files[0];
    assert_eq!(file.file_path, first);
    assert_eq!((file.insertions, file.deletions), (1, 1));
    assert_eq!(file.hunks.len(), 1, "hunks 从 changes 列反序列化");
    assert_eq!(file.hunks[0].lines, vec![" one", "-two", "+TWO"]);

    let second_turn = &turns[1];
    assert_eq!(second_turn.summary.turn_index, 1);
    assert_eq!(second_turn.summary.message_id, MessageId("m3".to_string()));
    assert_eq!(second_turn.files.len(), 1);
    assert_eq!(second_turn.files[0].file_path, second);
    assert!(second_turn.files[0].is_new_file, "工具结果标了 created");
    assert_eq!(
        (
            second_turn.files[0].insertions,
            second_turn.files[0].deletions
        ),
        (1, 0),
        "新建文件记全量新增"
    );
}

/// 查询软失败：会话不存在返回 `SessionNotFound`，会话存在但没有记录时返回空列表。
#[test]
fn queries_return_contract_shapes_for_unknown_session() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let unknown = SessionId::from("ffffffff-ffff-4fff-8fff-ffffffffffff");
    assert!(matches!(
        fixture.backup.get_session_files(&unknown),
        Err(FileHistoryError::SessionNotFound)
    ));
    assert!(matches!(
        fixture.backup.get_turn_diffs(&unknown),
        Err(FileHistoryError::SessionNotFound)
    ));
    assert!(
        fixture
            .backup
            .get_session_files(&fixture.session)
            .expect("known session")
            .is_empty()
    );
    assert!(
        fixture
            .backup
            .get_turn_diffs(&fixture.session)
            .expect("known session")
            .is_empty()
    );
}

/// 检查点与恢复：checkpoint 不改状态（成功返回），restore 空操作且保留备份与记录。
#[test]
fn checkpoint_and_restore_are_noops() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("edit post tool use");

    fixture
        .backup
        .checkpoint(&fixture.session, &checkpoint_ctx("m2"))
        .expect("checkpoint succeeds");
    fixture
        .backup
        .restore(&fixture.session)
        .expect("restore succeeds");

    assert_eq!(fixture.rows().len(), 1, "checkpoint/restore 不动文件历史");
    assert_eq!(fixture.backup_names().len(), 1, "备份文件保留");
}

/// `file-history/updated` 只在文件历史真正变化时发布：检查点不发，编辑落库与回退成功各发一次。
#[test]
fn history_updated_publishes_only_when_files_change() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let events = Arc::new(RecordingEvents::default());
    let fixture = Fixture::with_events(single_turn_messages("toolu_1"), events.clone());
    let file = fixture._temp.path().join("note.txt");
    // 编辑后内容：`beta` 已被替换成 `gamma`。
    write(&file, "alpha\ngamma\n");

    // 没有编辑的轮内检查点（纯问答轮次收口）：不发布。
    fixture
        .backup
        .checkpoint(&fixture.session, &checkpoint_ctx("m1"))
        .expect("checkpoint succeeds");
    assert!(events.published().is_empty(), "无变化的检查点不发布事件");

    // 编辑落库：发布一次，带本会话 ID。
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("edit post tool use");
    assert_eq!(events.published(), vec![fixture.session.clone()]);

    // 再次检查点：状态没变，不追加事件。
    fixture
        .backup
        .checkpoint(&fixture.session, &checkpoint_ctx("m2"))
        .expect("checkpoint succeeds");
    assert_eq!(events.published().len(), 1, "编辑后的检查点不追加事件");

    // 回退成功：文件被写回，发布一次。
    let effects = fixture
        .backup
        .effects_in_range(&fixture.session, &MessageId("m2".to_string()), None)
        .expect("effects in range");
    let report = fixture
        .backup
        .rollback(&fixture.session, &effects[0])
        .expect("rollback restores the file");
    assert_eq!(report.rolled_back, 1);
    assert_eq!(read(&file), "alpha\nbeta\n", "回退写回编辑前内容");
    assert_eq!(
        events.published(),
        vec![fixture.session.clone(), fixture.session.clone()],
        "回退成功发布一次"
    );

    // 幂等回退：没有改动文件，不发布。
    let report = fixture
        .backup
        .rollback(&fixture.session, &effects[0])
        .expect("second rollback is a no-op");
    assert_eq!((report.rolled_back, report.skipped), (0, 1));
    assert_eq!(events.published().len(), 2, "幂等回退不发布事件");
}

/// 总开关关闭：不建备份、不写记录、不登记 effect，服务侧查询空返回。
#[test]
fn tracking_is_noop_when_checkpointing_disabled() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let _guard = SwitchGuard;
    // SAFETY: 用例持有 env_lock。
    unsafe {
        std::env::set_var("CODEAGENT3_DISABLE_FILE_CHECKPOINTING", "true");
    }
    assert!(!file_history_enabled(), "关闭开关优先于其他判定");
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");

    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("disabled post tool use");

    assert!(fixture.rows().is_empty(), "关闭时不写记录");
    assert!(fixture.history.effects().is_empty(), "关闭时不登记变更");
    assert!(fixture.backup_names().is_empty(), "关闭时不写备份");
    assert!(
        fixture
            .backup
            .get_session_files(&fixture.session)
            .expect("disabled query")
            .is_empty(),
        "关闭时服务侧查询空返回"
    );
    assert!(
        fixture
            .backup
            .get_turn_diffs(&fixture.session)
            .expect("disabled query")
            .is_empty(),
        "关闭时轮次 diff 空返回"
    );
}

/// 配置：显式 `db_path` 优先，其次环境变量，否则系统临时目录下的固定文件名。
#[test]
fn config_resolves_db_path_in_documented_order() {
    let _env = support::env_lock::env_lock();
    let _guard = DbEnvGuard;
    // SAFETY: 用例持有 env_lock。
    unsafe {
        std::env::set_var("CODEAGENT3_FILE_HISTORY_DB", "from-env.db");
    }
    let default_config = FileBackupConfig::default();
    assert_eq!(
        default_config.resolve_db_path(),
        PathBuf::from("from-env.db"),
        "环境变量优先于缺省值"
    );
    let explicit = FileBackupConfig {
        db_path: Some(PathBuf::from("explicit.db")),
        backup_root: Some(PathBuf::from("explicit-backups")),
    };
    assert_eq!(
        explicit.resolve_db_path(),
        PathBuf::from("explicit.db"),
        "显式配置优先于环境变量"
    );
    // SAFETY: 用例持有 env_lock。
    unsafe {
        std::env::remove_var("CODEAGENT3_FILE_HISTORY_DB");
    }
    assert_eq!(
        default_config.resolve_db_path(),
        std::env::temp_dir().join("codeagent-file-history.db"),
        "缺省落在系统临时目录"
    );
}

/// 会话迁移后（会话服务不再认识该会话）查询按 `SessionNotFound` 上报，不影响其它会话的记录。
#[test]
fn unknown_session_does_not_see_other_session_records() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_1"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_1",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("edit post tool use");

    assert!(
        fixture
            .store
            .changes_for_session("ffffffff-ffff-4fff-8fff-ffffffffffff")
            .expect("other session rows")
            .is_empty(),
        "按会话隔离"
    );
    assert_eq!(
        fixture
            .store
            .latest_version(SESSION, &file)
            .expect("version"),
        Some(1)
    );
}

/// 会话视图里没有 `ToolUse` 块时：退化为最后一条 assistant 消息并仍写记录（不丢数据）。
#[test]
fn missing_tool_use_message_falls_back_to_last_assistant() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    // 工具调用 ID 不在会话视图里（模拟消息尚未落盘）。
    let fixture = Fixture::new(vec![
        user_message("m1", "please edit", "2026-12-01T00:00:00.000Z"),
        tool_message("m2", "toolu_known", "Edit"),
    ]);
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");
    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_unknown",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("post tool use");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 1, "定位失败也写记录");
    assert_eq!(rows[0].message_id, "m2", "退化为最后一条 assistant 消息");
    let effects = fixture.history.effects();
    assert_eq!(effects.len(), 1, "照常登记可逆变更");
    assert_eq!(effects[0].1.message_id, MessageId("m2".to_string()));
}

/// `diff_stats` 与 `changes_for` 的逐行统计：精确统计增删行数。
#[test]
fn diff_stats_counts_insertions_and_deletions() {
    use codeagent_plugin_session_management::codeagent::file_backup::{changes_for, diff_stats};

    let path = PathBuf::from("note.txt");
    let stats = diff_stats(&path, b"a\nb\nc\n", b"a\nB\nc\nd\n");
    assert_eq!(stats.files_changed, vec![path.clone()]);
    assert_eq!(stats.insertions, 2, "B 替换 b 记 1 增 1 删，d 追加记 1 增");
    assert_eq!(stats.deletions, 1);
    assert_eq!(diff_stats(&path, b"", b"only\n").insertions, 1);
    assert_eq!(diff_stats(&path, b"only\n", b"").deletions, 1);

    let changes = changes_for(
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n",
        "l1\nl2\nL3\nl4\nl5\nl6\nl7\nl8\n",
    );
    assert_eq!(changes.hunks.len(), 1);
    assert_eq!(changes.hunks[0].old_start, 1, "带 3 行上下文");
    assert_eq!(changes.hunks[0].lines[0], " l1");
    assert!(changes_for("same\n", "same\n").hunks.is_empty());
}

/// 消息类型参考值：确认按 user 消息分轮的判定字段。
#[test]
fn user_message_is_a_user_message() {
    let message = support::user_message("m1", "hi");
    assert!(matches!(message, Message::User(_)));
}

/// 旧库迁移：缺 `created` / `tool_use_id` 列的库在打开时补列，历史行按「非新建」读回。
#[test]
fn opens_legacy_database_and_adds_created_column() {
    let _env = support::env_lock::env_lock();
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("legacy.db");
    {
        let connection = rusqlite::Connection::open(&path).expect("open legacy database");
        connection
            .execute_batch(
                "CREATE TABLE file_history_changes (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, message_id TEXT,
                     uuid TEXT, message_index INTEGER, file_path TEXT, backup_file_name TEXT,
                     version INTEGER, changes TEXT, created_at TEXT, reverted INTEGER DEFAULT 0
                 );
                 INSERT INTO file_history_changes
                     (session_id, message_id, uuid, message_index, file_path, backup_file_name,
                      version, changes, created_at, reverted)
                 VALUES ('s', 'm', 'u', 0, 'f', 'b@v1', 1, '{}', '2026-01-01T00:00:00.000Z', 0);",
            )
            .expect("legacy schema");
    }

    let store = FileHistoryStore::open(&path).expect("open migrates the legacy schema");
    let rows = store.changes_for_session("s").expect("read legacy rows");
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].created, "历史行没有 created 列，按非新建读回");
    assert!(rows[0].tool_use_id.is_empty(), "历史行同样补了 tool_use_id");

    let record_id = store
        .insert_change(
            &codeagent_plugin_session_management::codeagent::file_backup::NewChange {
                session_id: "s",
                message_id: "m2",
                uuid: "u2",
                message_index: 1,
                file_path: Path::new("created.txt"),
                backup_file_name: "b@v2",
                version: 2,
                changes: "{}",
                created_at: "2026-01-01T00:00:01.000Z",
                tool_use_id: "toolu-2",
                created: true,
            },
        )
        .expect("insert new row")
        .expect("row inserted");
    let row = store
        .record(record_id)
        .expect("read record")
        .expect("record exists");
    assert!(row.created, "新行的 created 写回后可读");
}
/// `NotebookEdit` 的参数键是 `notebook_path`，不是 `file_path`；按工具名和参数名推断时它会漏记。
/// 工具上报文件变更后，file-backup 以上报内容为准。
#[test]
fn notebook_edit_is_recorded_from_the_reported_file_change() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_nb"));
    let file = fixture._temp.path().join("notes.ipynb");
    write(&file, "{\"cells\": []}\n");
    let caller = ToolAuthority::default()
        .caller(
            AgentId::new("agent-test"),
            fixture.session.clone(),
            Vec::new(),
        )
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new("toolu_nb"),
        name: ToolName::new("NotebookEdit").expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let structured = serde_json::json!({
        "notebook_path": file.to_string_lossy(),
        "committed": true,
        "error": null,
    });
    let result = ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(serde_json::json!({
            "notebook_path": file.to_string_lossy(),
            "mode": "replace",
        }))),
        None,
        Ok(ToolOutcome::Completed(ToolResult {
            content: "NotebookEdit done".to_owned(),
            structured: Some(structured),
            truncated: false,
            is_error: false,
        })),
        ToolExecutionState::Returned,
    )
    .with_file_edits(vec![ToolFileEdit::Changed {
        path: file.to_string_lossy().into_owned(),
    }]);
    futures_executor::block_on(fixture.backup.on_tool_result(&result)).expect("tool result");

    let rows = fixture.rows();
    assert_eq!(rows.len(), 1, "NotebookEdit 改了文件，应落一行");
    assert!(!rows[0].created, "编辑已有笔记本不是新建");
}

/// 没有上报文件变更的结果不再按工具名推断：工具没说自己改了文件，就不记。
#[test]
fn a_result_without_a_reported_file_change_records_nothing() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new(single_turn_messages("toolu_silent"));
    let file = fixture._temp.path().join("hello.txt");
    write(&file, "hello\n");
    let caller = ToolAuthority::default()
        .caller(
            AgentId::new("agent-test"),
            fixture.session.clone(),
            Vec::new(),
        )
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new("toolu_silent"),
        name: ToolName::new("Write").expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let result = ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(
            serde_json::json!({"file_path": file.to_string_lossy()}),
        )),
        None,
        Ok(ToolOutcome::Completed(ToolResult {
            content: "Write done".to_owned(),
            structured: Some(write_created_output(&file, "hello\n")),
            truncated: false,
            is_error: false,
        })),
        ToolExecutionState::Returned,
    );
    futures_executor::block_on(fixture.backup.on_tool_result(&result)).expect("tool result");

    assert!(fixture.rows().is_empty(), "没有上报文件变更时不应落库");
}

/// 会话不存在时写路径整条跳过：不建备份目录、不落历史行、不登记可逆变更、不发事件。
///
/// `PostToolUse` / `tool.execute.result` 的会话 ID 来自事件载荷，已删除或从未存在的 ID 也会
/// 走到这里；备份是会话的附属资源，为它造目录与记录会留下无人清理的孤儿。
#[test]
fn post_tool_use_for_an_unknown_session_writes_nothing() {
    let _env = support::env_lock::env_lock();
    clear_switches();
    let fixture = Fixture::new_unregistered(single_turn_messages("toolu_unknown"));
    let file = fixture._temp.path().join("note.txt");
    write(&file, "alpha\ngamma\n");

    futures_executor::block_on(fixture.backup.on_post_tool_use(post_tool_use(
        &fixture.session,
        "Edit",
        "toolu_unknown",
        edit_input(&file, "beta", "gamma"),
    )))
    .expect("未知会话按跳过处理，不把旁路失败成错误");

    assert!(fixture.rows().is_empty(), "不落历史行");
    assert!(
        !fixture.session_dir().exists(),
        "不为不存在的会话创建备份目录"
    );
    assert!(fixture.history.effects().is_empty(), "不登记可逆变更");
}
