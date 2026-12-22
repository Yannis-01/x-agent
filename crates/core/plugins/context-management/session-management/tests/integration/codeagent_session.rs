//! `session` 插件的集成测试：会话注册表、事件外溢、create/open/close 生命周期、工作目录变更与
//! 消息重置，消息操作与修订仲裁，会话列表/详情/导出与跨项目恢复判定，以及代理式会话检索。
//!
//! 时钟与随机源经 `Session::with_clock` / `with_random` 注入：时钟是每次调用 +1 的毫秒计数器
//! （首值 `1_735_670_000_000`，ISO 时间由毫秒换算），随机源是首值 `0xaa` 的递增计数器，因此默认
//! 分配的会话 ID 恒为 `00000000-0000-4000-8000-0000000000aa`；补全出的消息标识是互不相同的
//! UUID v4，消息 uuid 也互不相同。

use crate::support;
use context_management_contracts::session::ConversationMessageExt;
use context_management_contracts::session::MessageExt;
use support::*;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::codec::{init_entry, message_entry};
use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use codeagent_plugin_session_management::codeagent::session::ids::APP_VERSION;
use codeagent_plugin_session_management::codeagent::session::search::{
    NoRanker, SearchCandidate, SearchRanker,
};
use codeagent_plugin_session_management::codeagent::session::view_log::revision_id;
use codeagent_plugin_session_management::codeagent::session::{Clock, Random, Session};
use codeagent_plugin_session_management::codeagent::transcript::entry_value;
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::session::{
    CreateSessionParams, SessionApi, SessionCloseReason, SessionError, SessionHandle,
    SessionRestoreSource,
};
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, ConversationMessage, CrossProjectResumeResult,
    DeleteMessageError, InsertMessageError, ListSessionsParams, Message, MessageBlock, MessageId,
    MessageRange, MessageRevision, MessageView, MessageWriteError, ParentType, ReplaceMessageError,
    ResetMessagesError, RewindMessageError, SessionLogEntry, SessionResponse, SessionScope,
};
use context_management_contracts::transcript::transcript::{
    AppendReceipt, EntryBase, EntryInput, MetadataChangedEntry, MetadataEventSource,
};
use core_contracts::CancellationToken;
use core_contracts::WorkspaceId;
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// 测试台：真实契约层 + 内存转录后端、记录型事件订阅方、假元数据存储，以及注入了固定
/// 时钟与随机源的 `Session`。
struct Harness {
    _dir: tempfile::TempDir,
    backend: InMemoryBackend,
    session: Session,
    sink: RecordingEventSink,
    /// 会话元数据假件：查询与导出类测试经它布置标题、tag 等前提。
    meta: FakeMetaApi,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let backend = InMemoryBackend::new();
    let (transcript, pending) = transcript_service_with_pending(&backend);
    let (meta_service, meta) = meta_service();
    let sink = RecordingEventSink {
        events: Arc::default(),
        fail: Arc::default(),
        bindings: Arc::default(),
    };
    let session = Session::new(
        transcript,
        meta_service,
        Arc::new(sink.clone()),
        test_config(dir.path()),
        pending,
    )
    .with_clock(counting_clock())
    .with_random(counting_random());
    Harness {
        _dir: dir,
        backend,
        session,
        sink,
        meta,
    }
}

/// 每次调用 +1 的随机源计数器，首值 `0xaa`：默认会话 ID 恒为
/// `00000000-0000-4000-8000-0000000000aa`（版本位与变体位由生成函数固定），而补全出的
/// 消息 uuid 互不相同。
fn counting_random() -> Random {
    let counter = Mutex::new(0xaa_u128);
    Arc::new(move || {
        let mut value = counter.lock().unwrap();
        let current = *value;
        *value += 1;
        current
    })
}

/// 每次调用 +1 的毫秒计数器时钟，ISO 8601 由毫秒换算；首值 `1_735_670_000_000`。
fn counting_clock() -> Clock {
    let ticks = Mutex::new(1_735_670_000_000_u64);
    Arc::new(move || {
        let mut tick = ticks.lock().unwrap();
        let now_ms = *tick;
        *tick += 1;
        (now_ms, iso_from_ms(now_ms))
    })
}

/// epoch 毫秒对应的 ISO 8601 时间（毫秒精度，UTC）。
fn iso_from_ms(now_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(i64::try_from(now_ms).unwrap())
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 以给定 ID（`None` 由系统分配）和当前目录创建会话。
async fn create(h: &Harness, id: Option<&str>) -> SessionHandle {
    h.session
        .create_session(CreateSessionParams {
            session_id: id.map(SessionId::from),
            ..Default::default()
        })
        .await
        .unwrap()
}

/// 以给定 ID（`None` 由系统分配）在 `cwd` 下创建会话。
async fn create_in(h: &Harness, id: Option<&str>, cwd: &Path) -> SessionHandle {
    h.session
        .create_session(CreateSessionParams {
            session_id: id.map(SessionId::from),
            cwd: Some(cwd.to_path_buf()),
            ..Default::default()
        })
        .await
        .unwrap()
}

/// 向会话追加一条 id 与文本都是 `id` 的 user 消息，返回回执。
async fn append(h: &Harness, sid: &SessionId, id: &str) -> AppendReceipt {
    h.session
        .append_message(sid, user_message(id, id), None)
        .await
        .unwrap()
}

/// 消息视图里各消息的 id。
fn ids_of(view: &MessageView) -> Vec<&str> {
    view.messages
        .iter()
        .map(|m| m.head().id.0.as_str())
        .collect()
}

/// 断言消息标识是 UUID v4 文本（版本 4、变体 RFC 4122）。
fn assert_uuid_v4(id: &str) {
    let uuid = Uuid::parse_str(id).unwrap_or_else(|error| panic!("{id} is not a UUID: {error}"));
    assert_eq!(uuid.get_version_num(), 4, "{id}");
    assert_eq!(uuid.get_variant(), uuid::Variant::RFC4122, "{id}");
}

/// 消息视图里各消息的 uuid。
fn uuids_of(view: &MessageView) -> Vec<&str> {
    view.messages
        .iter()
        .map(|m| m.head().uuid.as_str())
        .collect()
}

/// 只含一条消息 `id` 的闭区间。
fn single(id: &str) -> MessageRange {
    MessageRange {
        start: MessageId(id.into()),
        end: MessageId(id.into()),
    }
}

/// 没有内容块的会话消息：通不过消息校验。
fn empty_message() -> Message {
    Message::User(ConversationMessage::new(Vec::new()))
}

/// 把 HEAD 写入形态（链字段在 `chain` 子对象里）的条目抬平成读取形态：链字段抬到顶层
/// （顶层已有的键优先），补上 `uuid` 与 `session_id`，`parent_uuid` 缺省为 `null`；
/// `is_meta` 等其余字段原样保留。
fn lift(session_id: &SessionId, uuid: &str, entry: Value) -> Value {
    let Value::Object(mut entry) = entry else {
        panic!("transcript entries are JSON objects");
    };
    if let Some(Value::Object(chain)) = entry.remove("chain") {
        for (key, value) in chain {
            entry.entry(key).or_insert(value);
        }
    }
    entry.insert("uuid".to_owned(), Value::String(uuid.to_owned()));
    entry.insert(
        "session_id".to_owned(),
        Value::String(session_id.as_str().to_owned()),
    );
    entry.entry("parent_uuid".to_owned()).or_insert(Value::Null);
    Value::Object(entry)
}

/// 带投影信封的 user 条目（读取形态），模拟本插件写入过的转录。
fn envelope_entry(session_id: &SessionId, id: &str, text: &str) -> Value {
    lift(
        session_id,
        &format!("{id}-uuid"),
        entry_value(EntryInput::TranscriptMessage(Box::new(message_entry(
            &user_message(id, text),
            Path::new("/proj"),
        )))),
    )
}

/// 读取形态的 init 条目，模拟本插件写入过的转录。
fn init_on_disk(
    session_id: &SessionId,
    cwd: &str,
    permission_mode: PermissionMode,
    parent: Option<&SessionId>,
) -> Value {
    let EntryInput::SessionInit(init) = init_entry(
        session_id,
        Path::new(cwd),
        permission_mode,
        None,
        parent,
        parent.map(|_| ParentType::Parent),
        "2026-12-01T00:00:00.000Z",
    ) else {
        unreachable!("init_entry always builds a session init entry")
    };
    lift(
        session_id,
        "init-uuid",
        entry_value(EntryInput::SessionInit(init)),
    )
}

/// `cd` 之后写下的 cwd 元数据事实（真实条目编码，读取形态）。
fn cwd_metadata_entry(session_id: &SessionId, directory: &str, deleted: bool) -> Value {
    let entry = MetadataChangedEntry {
        base: EntryBase {
            session_id: session_id.as_str().to_owned(),
        },
        plugin_name: codeagent_plugin_session_management::codeagent::session_meta_cwd::PLUGIN_NAME
            .to_owned(),
        name: codeagent_plugin_session_management::codeagent::session_meta_cwd::CWD_FIELD
            .to_owned(),
        value: (!deleted).then(|| Value::String(directory.to_owned())),
        deleted,
        source: if deleted {
            MetadataEventSource::Delete
        } else {
            MetadataEventSource::Set
        },
        metadata_projection_revision: 1,
        expected_metadata_projection_revision: None,
    };
    lift(
        session_id,
        &format!("cwd-{directory}"),
        entry_value(EntryInput::MetadataChanged(entry)),
    )
}

#[tokio::test]
async fn create_session_registers_synchronously_without_writing_the_transcript() {
    let h = harness();
    let handle = create(&h, None).await;
    assert_eq!(
        handle.context.session_id.as_str(),
        "00000000-0000-4000-8000-0000000000aa"
    );
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(plain_canonical(&std::env::current_dir().unwrap()).as_path())
    );
    assert!(handle.context.workspace.id.is_none());
    assert!(handle.generation > 0);
    // 创建只登记待落盘的 init：不调用 `create_transcripts`，磁盘上没有条目。
    assert!(h.backend.created().is_empty());
    assert!(h.backend.entries(&handle.context.session_id).is_empty());
    assert!(matches!(
        h.sink.events.lock().unwrap().as_slice(),
        [RecordedEvent::Created(event_session, p)] if *event_session == handle.context.session_id
    ));
    assert_eq!(h.session.active_session_count(), 1);

    // 第一条消息触发落盘：先写 init 再写消息。
    append(&h, &handle.context.session_id, "a").await;
    assert_eq!(
        h.backend.created(),
        std::slice::from_ref(&handle.context.session_id)
    );
    let init = &h.backend.entries(&handle.context.session_id)[0];
    // init 是独立条目：`type=system` 加 `subtype=init`，会话身份字段平铺在条目顶层。
    assert_eq!(init["type"], "system");
    assert_eq!(init["subtype"], "init");
    assert_eq!(init["permissionMode"], "default");
    assert!(
        init.get("message").is_none_or(Value::is_null),
        "init entries carry no message envelope: {init}"
    );
    assert_eq!(
        h.backend.entries(&handle.context.session_id)[1]["type"],
        "user"
    );
    assert_eq!(
        h.session.get_cwd(&handle.context.session_id).unwrap(),
        handle.context.workspace.cwd.as_deref().unwrap()
    );
}

#[tokio::test]
async fn create_session_uses_supplied_identity_cwd_and_parent() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let params = CreateSessionParams {
        session_id: Some("abc".into()),
        cwd: Some(work.clone()),
        parent_session_id: Some("p".into()),
        permission_mode: Some(PermissionMode::Plan),
        ..Default::default()
    };
    let handle = h.session.create_session(params).await.unwrap();
    assert_eq!(handle.context.session_id.as_str(), "abc");
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(plain_canonical(&work).as_path())
    );
    assert_eq!(handle.context.original_cwd, plain_canonical(&work));
    assert_eq!(
        h.session.get_create_cwd(&"abc".into()).unwrap(),
        plain_canonical(&work)
    );
    assert_eq!(
        handle
            .context
            .parent_session_id
            .as_ref()
            .map(|p| p.as_str()),
        Some("p")
    );
    // 新建会话的项目目录由创建目录推导：数据目录是它下面的会话目录。
    assert_eq!(
        handle.context.session_project_dir,
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(&plain_canonical(&work)))
    );
    assert_eq!(
        h.session.get_session_data_dir(&"abc".into()).unwrap(),
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(&plain_canonical(&work)))
            .join("abc")
    );
    assert!(
        matches!(
            h.sink.events.lock().unwrap().as_slice(),
            [RecordedEvent::Created(_, payload)]
                if payload.params.get("permission_mode").and_then(Value::as_str)
                    == Some("plan")
        ),
        "typed permission mode is also published to session/created listeners"
    );
    // 父会话与形态是事件里的事实，不靠订阅方回读注册表：子代理会话据此归到父会话下。
    assert!(
        matches!(
            h.sink.events.lock().unwrap().as_slice(),
            [RecordedEvent::Created(_, payload)]
                if payload.parent_session_id.as_ref().map(SessionId::as_str) == Some("p")
                    && payload.parent_type == ParentType::Parent
        ),
        "session/created carries the parent session and the session form"
    );
    // init 随第一条消息落盘。
    append(&h, &"abc".into(), "a").await;
    assert_eq!(
        h.backend.entries(&"abc".into())[0]["permissionMode"],
        "plan"
    );
    assert_eq!(h.backend.entries(&"abc".into())[0]["parentSessionId"], "p");
    assert_eq!(h.backend.entries(&"abc".into())[0]["parentType"], "parent");
}

/// 会话数据目录 = `{config_home}/projects/{sanitize(cwd)}/{session_id}`，`cwd` 是当前工作目录：
/// `cd` 之后目录跟着走，创建时的工作目录与它的项目目录都不变。
#[tokio::test]
async fn session_data_dir_is_the_session_directory_under_the_current_project() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    h.session
        .create_session(CreateSessionParams {
            session_id: Some("abc".into()),
            cwd: Some(work.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        h.session.get_session_data_dir(&"abc".into()).unwrap(),
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(&plain_canonical(&work)))
            .join("abc")
    );
    let next = h._dir.path().join("next");
    std::fs::create_dir(&next).unwrap();
    h.session.change_cwd(&"abc".into(), next.clone()).unwrap();
    assert_eq!(
        h.session.get_session_data_dir(&"abc".into()).unwrap(),
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(&next))
            .join("abc")
    );
    assert_eq!(
        h.session.get_create_cwd(&"abc".into()).unwrap(),
        plain_canonical(&work)
    );
    assert!(matches!(
        h.session.get_session_data_dir(&"ghost".into()),
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn create_session_disposes_the_previous_session_first() {
    let h = harness();
    let previous = create(&h, Some("old")).await;
    // 关闭链的 flush 只对已落盘的会话发生：先写一条消息把旧会话落盘。
    append(&h, &previous.context.session_id, "a").await;
    h.session
        .create_session(CreateSessionParams {
            session_id: Some("new".into()),
            dispose_session_id: Some("old".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let events = h.sink.events.lock().unwrap();
    let closed = events
        .iter()
        .position(|e| matches!(e, RecordedEvent::Closed(event_session, p) if event_session.as_str() == "old"))
        .unwrap();
    let created = events
        .iter()
        .position(|e| matches!(e, RecordedEvent::Created(event_session, p) if event_session.as_str() == "new"))
        .unwrap();
    assert!(closed < created);
    // dispose 链先 flush 旧会话的转录，再发射 closed。
    assert_eq!(h.backend.flushed(), [SessionId::from("old")]);
    assert!(matches!(
        h.session.get_cwd(&"old".into()),
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn create_session_without_persistence_skips_the_transcript() {
    let h = harness();
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("ephemeral".into()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(h.backend.created().is_empty());
    assert_eq!(handle.context.session_id.as_str(), "ephemeral");
}

#[tokio::test]
async fn create_session_rejects_bad_input_without_registering() {
    let h = harness();
    let empty = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(String::new().into()),
            ..Default::default()
        })
        .await;
    assert!(matches!(empty, Err(SessionError::InvalidInput(_))));
    let missing = h
        .session
        .create_session(CreateSessionParams {
            cwd: Some(PathBuf::from("/definitely/missing/dir")),
            ..Default::default()
        })
        .await;
    assert!(matches!(missing, Err(SessionError::InvalidInput(_))));
    create(&h, Some("dup")).await;
    let again = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("dup".into()),
            ..Default::default()
        })
        .await;
    assert!(matches!(again, Err(SessionError::InvalidInput(_))));
    assert_eq!(h.session.active_session_count(), 1);
}

#[tokio::test]
async fn create_session_defers_transcript_failures_to_the_first_write() {
    let h = harness();
    h.backend.fail_create(true);
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("broken".into()),
            ..Default::default()
        })
        .await
        .expect("creating a session no longer touches the transcript");
    // 创建不碰转录：后端故障不影响登记，也不会提前调用 `create_transcripts`。
    assert_eq!(h.session.active_session_count(), 1);
    assert!(h.backend.created().is_empty());
    let failed = h
        .session
        .append_message(&handle.context.session_id, user_message("a", "a"), None)
        .await;
    assert!(matches!(
        failed,
        Err(AppendMessageError::Write(MessageWriteError::Transcript(_)))
    ));
    // 物化失败保留登记：后端恢复后同一次会话可以继续落盘，init 仍在最前。
    h.backend.fail_create(false);
    append(&h, &handle.context.session_id, "a").await;
    assert_eq!(
        h.backend.entries(&handle.context.session_id)[0]["subtype"],
        "init"
    );
}

#[tokio::test]
async fn create_session_succeeds_when_created_listeners_fail() {
    let h = harness();
    h.sink.fail.store(true, Ordering::SeqCst);
    assert!(
        h.session
            .create_session(CreateSessionParams::default())
            .await
            .is_ok()
    );
    assert_eq!(h.session.active_session_count(), 1);
}

#[tokio::test]
async fn open_session_returns_not_found_without_a_transcript() {
    let h = harness();
    assert!(matches!(
        h.session.open_session(&"ghost".into(), None, None).await,
        Err(SessionError::NotFound)
    ));
    assert_eq!(h.session.active_session_count(), 0);
}

#[tokio::test]
async fn open_session_restores_messages_cwd_and_emits_events() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(
                &sid,
                "/proj",
                PermissionMode::Plan,
                Some(&SessionId::from("p")),
            ),
            envelope_entry(&sid, "msg-1", "first"),
            envelope_entry(&sid, "msg-2", "second"),
        ],
    );
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    // 恢复只重放消息记录；init 不占消息日志的修订号，与实时写入一致。
    assert_eq!(view.revision.revision_id, "2");
    let ids: Vec<_> = view
        .messages
        .iter()
        .map(|m| m.head().id.0.clone())
        .collect();
    assert_eq!(ids, ["msg-1", "msg-2"]);
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/proj"))
    );
    assert_eq!(
        handle
            .context
            .parent_session_id
            .as_ref()
            .map(|p| p.as_str()),
        Some("p")
    );
    let events = h.sink.events.lock().unwrap();
    // 恢复只发 `state_restored`：`created` 是新建语义（触发元数据初值），不能在恢复时重发。
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        RecordedEvent::StateRestored(event_session, p)
            if *event_session == sid
                && p.source == SessionRestoreSource::Open
                && p.parent_session_id.as_ref().map(SessionId::as_str) == Some("p")
                && p.parent_type == Some(ParentType::Parent)
    ));
}

/// 重新打开会话时当前目录取转录里最后一次 cwd 元数据事实，创建目录仍是 init 记录。
#[tokio::test]
async fn open_session_restores_the_last_cwd_from_metadata_changed() {
    let h = harness();
    let sid = SessionId::from("restored");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", PermissionMode::Default, None),
            envelope_entry(&sid, "msg-1", "first"),
            cwd_metadata_entry(&sid, "/after-cd", false),
            cwd_metadata_entry(&sid, "/after-second-cd", false),
        ],
    );
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/after-second-cd"))
    );
    assert_eq!(
        h.session.get_cwd(&sid).unwrap(),
        Path::new("/after-second-cd")
    );
    assert_eq!(h.session.get_create_cwd(&sid).unwrap(), Path::new("/proj"));
}

/// 未登记会话的列表与详情都使用元数据里的当前目录。
#[tokio::test]
async fn unregistered_session_queries_report_the_cwd_metadata() {
    let h = harness();
    let sid = SessionId::from("switched");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", PermissionMode::Default, None),
            envelope_entry(&sid, "msg-1", "hi"),
        ],
    );
    h.meta.insert_with_plugin(
        &sid,
        "session-meta-cwd",
        "cwd",
        MetaValue::String("/after-cd".to_owned()),
    );
    h.meta.insert(&sid, "first_prompt", json!("hi"));
    let response = h.session.get_session(&sid).await.unwrap();
    assert_eq!(response.info.directory, Path::new("/after-cd"));
    let listed = h
        .session
        .list_sessions(ListSessionsParams {
            scope: Some(SessionScope::All),
            ..Default::default()
        })
        .await
        .unwrap();
    let listed = listed
        .iter()
        .find(|session| session.info.id == sid)
        .expect("the seeded session is listed");
    assert_eq!(listed.info.directory, Path::new("/after-cd"));
}

#[tokio::test]
async fn open_session_projects_foreign_entries_without_envelope() {
    let h = harness();
    let sid = SessionId::from("legacy");
    h.backend.seed(
        &sid,
        vec![
            serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"hi"}]}}),
            serde_json::json!({"type":"custom-title","customTitle":"x"}),
            serde_json::json!({"type":"assistant","uuid":"u2","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"hello"}]}}),
        ],
    );
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/old"))
    );
    let view = h.session.get_session_messages(&sid, None).unwrap();
    let ids: Vec<_> = view
        .messages
        .iter()
        .map(|m| m.head().id.0.as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        assert_uuid_v4(id);
    }
    // 没有标识的旧条目按记录序号派生：两条消息不会重号。
    assert_ne!(ids[0], ids[1]);
    assert!(
        matches!(view.messages[1], Message::Assistant(_)),
        "条目顶层的 type 决定消息类型"
    );
    assert!(
        matches!(
            view.messages[1].blocks(),
            [MessageBlock::Text { text }] if text == "hello"
        ),
        "内容块按 type 读取：{:?}",
        view.messages[1]
    );
}

#[tokio::test]
async fn attachment_message_is_written_as_an_attachment_entry_and_reopens() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    let content = json!("2026-12-08");
    let attachment = attachment_message("date_change", content.clone());
    h.session
        .append_message(&sid, attachment, None)
        .await
        .unwrap();
    // 盘上形态：`type=attachment`，提供方类型与元数据收在内层 `message` 里。
    let entries = h.backend.entries(&sid);
    let stored = entries
        .iter()
        .find(|entry| entry["type"] == "attachment")
        .expect("attachment entry is on disk");
    assert_eq!(stored["message"]["type"], "date_change");
    assert_eq!(stored["message"]["content"], content);
    assert!(
        stored.get("subtype").is_none(),
        "attachment entries carry no top-level provider type: {stored}"
    );
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    let restored = view
        .messages
        .iter()
        .find(|message| matches!(message, Message::Attachment(_)))
        .expect("attachment message is restored into the view");
    let body = restored
        .provider()
        .expect("attachment messages carry provider metadata");
    assert_eq!(body.subtype, "date_change");
    assert_eq!(body.content, content);
}

#[tokio::test]
async fn open_session_projects_an_attachment_entry_without_envelope() {
    let h = harness();
    let sid = SessionId::from("attachments");
    h.backend.seed(
        &sid,
        vec![
            serde_json::json!({"type":"user","uuid":"u1","timestamp":"2026-12-08T00:00:00.000Z","message":{"id":"msg-1","role":"user","content":"hi"}}),
            serde_json::json!({"type":"attachment","uuid":"a1","timestamp":"2026-12-08T00:00:01.000Z","message":{"type":"date_change","content":"2026-12-08"}}),
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(view.messages.len(), 2);
    let attachment = &view.messages[1];
    assert!(matches!(attachment, Message::Attachment(_)));
    assert_uuid_v4(&attachment.head().id.0);
    assert_ne!(attachment.head().id, view.messages[0].head().id);
    assert_eq!(attachment.head().uuid, "a1");
    assert_eq!(attachment.head().timestamp, "2026-12-08T00:00:01.000Z");
    let body = attachment
        .provider()
        .expect("attachment messages carry provider metadata");
    assert_eq!(body.subtype, "date_change");
    assert_eq!(body.content, json!("2026-12-08"));
}

/// 没有标识的旧条目按「会话 ID + 记录序号」派生标识：同一份转录每次恢复都得到同一个标识。
#[tokio::test]
async fn restore_fills_missing_ids_with_stable_uuids() {
    let h = harness();
    let sid = SessionId::from("legacy-stable");
    h.backend.seed(
        &sid,
        vec![
            // 不带消息标识：恢复时按「会话 ID + 记录序号」派生。
            serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","message":{"role":"user","content":"hi"}}),
            serde_json::json!({"type":"attachment","uuid":"a1","timestamp":"t","message":{"type":"date_change","content":"2026-12-08"}}),
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    let first: Vec<String> = h
        .session
        .get_session_messages(&sid, None)
        .unwrap()
        .messages
        .iter()
        .map(|message| message.head().id.0.clone())
        .collect();
    for id in &first {
        assert_uuid_v4(id);
    }
    assert_ne!(first[0], first[1]);

    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let second: Vec<String> = h
        .session
        .get_session_messages(&sid, None)
        .unwrap()
        .messages
        .iter()
        .map(|message| message.head().id.0.clone())
        .collect();
    assert_eq!(first, second);
}

#[tokio::test]
async fn open_session_is_idempotent_for_a_registered_session() {
    let h = harness();
    let created = create(&h, Some("twice")).await;
    let opened = h
        .session
        .open_session(&"twice".into(), Some(PathBuf::from("/ignored")), None)
        .await
        .unwrap();
    assert_eq!(opened.generation, created.generation);
    assert_eq!(h.session.active_session_count(), 1);
    assert_eq!(h.sink.events.lock().unwrap().len(), 1);
}

// ---- 以下补充测试覆盖上面 11 个简报用例没有走到的创建/恢复分支 ----

#[tokio::test]
async fn create_session_writes_the_workspace_id_into_the_init_entry() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    h.session
        .create_session(CreateSessionParams {
            session_id: Some("ws".into()),
            cwd: Some(work),
            workspace_id: Some(WorkspaceId::from("team-a")),
            ..Default::default()
        })
        .await
        .unwrap();
    // init 随第一条消息落盘，是独立条目：工作区 ID 平铺在条目顶层。
    append(&h, &"ws".into(), "a").await;
    assert_eq!(h.backend.entries(&"ws".into())[0]["workspaceId"], "team-a");
    assert_eq!(
        h.session.get_workspace_id(&"ws".into()).unwrap(),
        Some(WorkspaceId::from("team-a"))
    );
}

#[tokio::test]
async fn create_session_ignores_an_unknown_session_to_dispose() {
    let h = harness();
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("next".into()),
            dispose_session_id: Some("ghost".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(handle.context.session_id.as_str(), "next");
    // 未登记的旧会话不产生 closed 事件。
    assert!(matches!(
        h.sink.events.lock().unwrap().as_slice(),
        [RecordedEvent::Created(event_session, p)] if event_session.as_str() == "next"
    ));
}

#[tokio::test]
async fn create_session_rejects_a_registered_id_before_disposing_the_previous_session() {
    let h = harness();
    create(&h, Some("taken")).await;
    create(&h, Some("current")).await;
    let result = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("taken".into()),
            dispose_session_id: Some("current".into()),
            ..Default::default()
        })
        .await;
    assert!(matches!(result, Err(SessionError::InvalidInput(_))));
    // 注定失败的请求不得先销毁待切换的旧会话。
    assert!(h.session.get_cwd(&"current".into()).is_ok());
    assert!(
        h.sink
            .events
            .lock()
            .unwrap()
            .iter()
            .all(|event| { !matches!(event, RecordedEvent::Closed(..)) })
    );
    assert_eq!(h.session.active_session_count(), 2);
}

#[tokio::test]
async fn disposing_an_ephemeral_session_skips_the_transcript_flush() {
    let h = harness();
    h.session
        .create_session(CreateSessionParams {
            session_id: Some("ephemeral".into()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap();
    h.session
        .create_session(CreateSessionParams {
            session_id: Some("next".into()),
            dispose_session_id: Some("ephemeral".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(h.backend.flushed().is_empty());
    // 根本不发起 flush，而不是发起了但失败（临时会话在转录层没有登记，flush 会报后端不可用）。
    assert!(h.backend.flush_requests().is_empty());
    assert!(matches!(
        h.session.get_cwd(&"ephemeral".into()),
        Err(SessionError::NotFound)
    ));
    assert_eq!(h.session.active_session_count(), 1);
    let events = h.sink.events.lock().unwrap();
    let closed = events
        .iter()
        .position(|e| matches!(e, RecordedEvent::Closed(event_session, p) if event_session.as_str() == "ephemeral"))
        .unwrap();
    let created = events
        .iter()
        .position(|e| matches!(e, RecordedEvent::Created(event_session, p) if event_session.as_str() == "next"))
        .unwrap();
    assert!(closed < created);
}

#[tokio::test]
async fn open_session_treats_an_empty_transcript_as_not_found() {
    let h = harness();
    let sid = SessionId::from("empty");
    h.backend.seed(&sid, Vec::new());
    assert!(matches!(
        h.session.open_session(&sid, None, None).await,
        Err(SessionError::NotFound)
    ));
    assert_eq!(h.session.active_session_count(), 0);
    assert!(h.sink.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn open_session_applies_the_cwd_override_and_keeps_the_recorded_project() {
    let h = harness();
    let sid = SessionId::from("moved");
    h.backend.seed(
        &sid,
        vec![init_on_disk(&sid, "/proj", PermissionMode::Default, None)],
    );
    let handle = h
        .session
        .open_session(&sid, Some(PathBuf::from("/override")), None)
        .await
        .unwrap();
    // 覆写只改变本次的当前工作目录；创建目录与项目目录仍取转录记录的目录。
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(Path::new("/override"))
    );
    assert_eq!(handle.context.original_cwd, Path::new("/proj"));
    assert_eq!(
        handle.context.session_project_dir,
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(Path::new("/proj")))
    );
    assert_eq!(
        h.session.get_session_data_dir(&sid).unwrap(),
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(Path::new("/proj")))
            .join(sid.as_str())
    );
    assert!(matches!(
        h.sink.events.lock().unwrap().as_slice(),
        [RecordedEvent::StateRestored(..)]
    ));
}

#[tokio::test]
async fn concurrent_opens_of_the_same_session_share_one_registration() {
    let h = harness();
    let sid = SessionId::from("racy");
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", PermissionMode::Default, None),
            envelope_entry(&sid, "msg-1", "only"),
        ],
    );
    // 两次恢复都停在转录读取里，再一起到达登记步骤：后来者命中"ID 已登记"分支。
    h.backend.yield_reads(true);
    let (first, second) = tokio::join!(
        h.session.open_session(&sid, None, None),
        h.session.open_session(&sid, None, None),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    // 后来者拿到先到者的句柄，而不是覆盖注册表后拿回自己的代次。
    assert_eq!(second.generation, first.generation);
    assert_eq!(h.session.active_session_count(), 1);
    assert!(matches!(
        h.sink.events.lock().unwrap().as_slice(),
        [RecordedEvent::StateRestored(event_session, p)] if *event_session == sid
    ));
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(
        view.messages
            .iter()
            .map(|m| m.head().id.0.as_str())
            .collect::<Vec<_>>(),
        ["msg-1"]
    );
}

// ---- 消息操作：追加、替换、插入、删除、回退与修订仲裁 ----

#[tokio::test]
async fn append_assigns_ids_and_uuids_and_persists() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    let receipt = h
        .session
        .append_message(&sid, user_message("", "hi"), None)
        .await
        .unwrap();
    assert_eq!(receipt.revision, 1);
    assert_eq!(receipt.receipt_id, "s:1");
    assert!(!receipt.uuid.is_empty());
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(
        view.revision,
        MessageRevision {
            revision_id: "1".into()
        }
    );
    assert_uuid_v4(&view.messages[0].head().id.0);
    assert_eq!(view.messages[0].head().uuid, receipt.uuid);
    assert_eq!(h.backend.entries(&sid).len(), 2); // init + message
}

#[tokio::test]
async fn append_rejects_stale_revisions_unknown_sessions_and_invalid_messages() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    assert!(
        h.session
            .append_message(&sid, user_message("a", "a"), Some(revision_id(0)))
            .await
            .is_ok()
    );
    assert!(matches!(
        h.session
            .append_message(&sid, user_message("b", "b"), Some(revision_id(0)))
            .await,
        Err(AppendMessageError::Write(MessageWriteError::StaleRevision {
            expected,
            actual
        })) if expected == revision_id(0) && actual == revision_id(1)
    ));
    assert_eq!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .len(),
        1
    );
    assert!(matches!(
        h.session
            .append_message(&"ghost".into(), user_message("x", "x"), None)
            .await,
        Err(AppendMessageError::Write(
            MessageWriteError::SessionNotFound
        ))
    ));
    let mut empty = empty_message();
    empty.head_mut().id = MessageId("e".into());
    assert!(matches!(
        h.session.append_message(&sid, empty, None).await,
        Err(AppendMessageError::InvalidMessage(_))
    ));
}

#[tokio::test]
async fn replace_writes_a_single_op_and_keeps_uuids_stable() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c", "d"] {
        append(&h, &sid, id).await;
    }
    let d_uuid = h.session.get_session_messages(&sid, None).unwrap().messages[3]
        .head()
        .uuid
        .clone();
    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: MessageId("b".into()),
                end: MessageId("c".into()),
            },
            vec![user_message("x", "x")],
            None,
        )
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "x", "d"]);
    // v2：后缀不重写，d 的 uuid 保持不变。
    assert_eq!(view.messages[2].head().uuid, d_uuid);
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 6); // init, a, b, c, d, op
    assert_eq!(disk[5]["subtype"], "replace");
    assert_eq!(disk[5]["from"], disk[2]["uuid"]);
    assert_eq!(disk[5]["to"], disk[3]["uuid"]);
    let with = disk[5]["with"].as_array().unwrap();
    assert_eq!(with.len(), 1);
    assert_eq!(with[0]["message"]["content"], "x");
}

#[tokio::test]
async fn replace_rejects_invalid_ranges_and_stale_revisions() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    let reversed = MessageRange {
        start: MessageId("b".into()),
        end: MessageId("a".into()),
    };
    assert!(matches!(
        h.session
            .replace_message(&sid, reversed.clone(), vec![], None)
            .await,
        Err(ReplaceMessageError::InvalidRange(r)) if r == reversed
    ));
    let unknown = MessageRange {
        start: MessageId("zz".into()),
        end: MessageId("b".into()),
    };
    assert!(matches!(
        h.session
            .replace_message(&sid, unknown.clone(), vec![], None)
            .await,
        Err(ReplaceMessageError::InvalidRange(r)) if r == unknown
    ));
    assert!(matches!(
        h.session
            .replace_message(&sid, reversed, vec![], Some(revision_id(0)))
            .await,
        Err(ReplaceMessageError::Write(
            MessageWriteError::StaleRevision { .. }
        ))
    ));
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a", "b"]
    );
}

#[tokio::test]
async fn insert_before_anchor_or_appends_at_the_end() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    h.session
        .insert_message(
            &sid,
            Some(MessageId("a".into())),
            vec![user_message("z", "z")],
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["z", "a", "b"]
    );
    h.session
        .insert_message(&sid, None, vec![user_message("e", "e")], None)
        .await
        .unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["z", "a", "b", "e"]
    );
    assert!(matches!(
        h.session
            .insert_message(&sid, Some(MessageId("nope".into())), vec![], None)
            .await,
        Err(InsertMessageError::AnchorNotFound(id)) if id == MessageId("nope".into())
    ));
}

#[tokio::test]
async fn delete_removes_the_range_and_rewrites_the_suffix() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c"] {
        append(&h, &sid, id).await;
    }
    h.session
        .delete_message(
            &sid,
            MessageRange {
                start: MessageId("b".into()),
                end: MessageId("c".into()),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a"]
    );
    assert!(matches!(
        h.session
            .delete_message(
                &sid,
                MessageRange {
                    start: MessageId("c".into()),
                    end: MessageId("c".into())
                },
                None
            )
            .await,
        Err(DeleteMessageError::InvalidRange(_))
    ));
}

#[tokio::test]
async fn rewind_removes_the_anchor_and_everything_after() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c"] {
        append(&h, &sid, id).await;
    }
    assert!(matches!(
        h.session
            .rewind_message(&sid, MessageId("nope".into()), None)
            .await,
        Err(RewindMessageError::AnchorNotFound(_))
    ));
    h.session
        .rewind_message(&sid, MessageId("c".into()), None)
        .await
        .unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a", "b"]
    );
    // v2：回退只多一条 op 条目，盘上内容条目原样保留。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 5); // init, a, b, c, op
    assert_eq!(disk[4]["subtype"], "rewind");
    assert_eq!(disk[4]["anchor"], disk[3]["uuid"]);
    h.session
        .rewind_message(&sid, MessageId("a".into()), None)
        .await
        .unwrap();
    assert!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .is_empty()
    );
    // 回退首条消息：op 锚在该消息 uuid 上，init 条目保持原样。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk[0]["subtype"], "init");
    assert_eq!(disk.len(), 6);
    assert_eq!(disk[5]["subtype"], "rewind");
    assert_eq!(disk[5]["anchor"], disk[1]["uuid"]);
}

/// 一次模型回复的每个内容块各写一行、共用同一个消息标识：按标识删除这一条消息时，它的每一行
/// 都要一起删掉，不能只删第一行。
#[tokio::test]
async fn deleting_a_message_removes_every_row_that_shares_its_id() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    // 同一条回复的两块：同一个消息标识，各占一行。
    for content in [
        vec![MessageBlock::Thinking {
            thinking: "想".into(),
        }],
        vec![MessageBlock::Text { text: "答".into() }],
    ] {
        h.session
            .append_message(&sid, message("reply", Message::Assistant, content), None)
            .await
            .unwrap();
    }
    append(&h, &sid, "b").await;
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a", "reply", "reply", "b"]
    );

    h.session
        .delete_message(&sid, single("reply"), None)
        .await
        .unwrap();

    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a", "b"]
    );
}

#[tokio::test]
async fn concurrent_appends_with_expected_revision_serialize_per_session() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    let (first, second) = tokio::join!(
        h.session
            .append_message(&sid, user_message("b", "b"), Some(revision_id(1))),
        h.session
            .append_message(&sid, user_message("c", "c"), Some(revision_id(1))),
    );
    assert_ne!(first.is_ok(), second.is_ok());
    assert_eq!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .len(),
        2
    );
}

#[tokio::test]
async fn get_session_messages_returns_exact_snapshots() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    assert_eq!(
        ids_of(
            &h.session
                .get_session_messages(&sid, Some(&revision_id(1)))
                .unwrap()
        ),
        ["a"]
    );
    assert!(matches!(
        h.session.get_session_messages(&sid, Some(&revision_id(9))),
        Err(SessionError::InvalidInput(_))
    ));
    assert!(matches!(
        h.session.get_session_messages(
            &sid,
            Some(&MessageRevision {
                revision_id: "x".into()
            })
        ),
        Err(SessionError::InvalidInput(_))
    ));
    assert!(matches!(
        h.session.get_session_messages(&"ghost".into(), None),
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn message_writes_without_persistence_stay_in_memory() {
    let h = harness();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("mem".into()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    append(&h, &sid, "a").await;
    assert!(h.backend.entries(&sid).is_empty());
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a"]
    );
}

#[tokio::test]
async fn transcript_failures_map_to_write_errors_without_changing_the_view() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    h.backend.fail_append(true);
    assert!(matches!(
        h.session
            .append_message(&sid, user_message("b", "b"), None)
            .await,
        Err(AppendMessageError::Write(MessageWriteError::Transcript(_)))
    ));
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a"]
    );
}

// ---- 以下补充测试覆盖上面 11 个简报用例没有走到的消息写入分支 ----

#[tokio::test]
async fn empty_ids_are_replaced_with_fresh_uuids() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    // 调用方显式给出的标识原样保留（例如模型回复 ID）。
    append(&h, &sid, "model-reply").await;
    // 空标识取新的 UUID v4，且不与显式标识重号。
    h.session
        .append_message(&sid, user_message("", "hi"), None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    let ids = ids_of(&view);
    assert_eq!(ids[0], "model-reply");
    assert_eq!(ids.len(), 2);
    assert_uuid_v4(ids[1]);
    // 同一批里的多条空 id 消息各自取新的 UUID v4。
    h.session
        .insert_message(
            &sid,
            None,
            vec![user_message("", "a"), user_message("", "b")],
            None,
        )
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    let ids = ids_of(&view);
    assert_eq!(ids.len(), 4);
    assert_eq!(ids[0], "model-reply");
    for id in &ids[1..] {
        assert_uuid_v4(id);
    }
    let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len());
}

#[tokio::test]
async fn edits_at_the_first_message_anchor_on_the_init_entry_and_report_receipts() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c"] {
        append(&h, &sid, id).await;
    }
    let before = h.session.get_session_messages(&sid, None).unwrap();
    let b_uuid = before.messages[1].head().uuid.clone();
    let b_timestamp = before.messages[1].head().timestamp.clone();
    let c_uuid = before.messages[2].head().uuid.clone();

    // 替换首条 a：视图变成 [x, b, c]，b/c 的 uuid 与 timestamp 不变，盘上只追加一条 replace op。
    let receipt = h
        .session
        .replace_message(&sid, single("a"), vec![user_message("x", "x")], None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["x", "b", "c"]);
    assert_eq!(view.messages[1].head().uuid, b_uuid);
    assert_eq!(view.messages[1].head().timestamp, b_timestamp);
    assert_eq!(view.messages[2].head().uuid, c_uuid);
    // 回执报告新的会话修订，uuid 是首条写入消息 x 的。
    assert_eq!(receipt.revision, 4);
    assert_eq!(receipt.entry_seq, 4);
    assert_eq!(receipt.receipt_id, "s:4");
    assert_eq!(receipt.uuid, view.messages[0].head().uuid);
    // 盘上：init, a, b, c, op；op 的区间就是 a 自己。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 5);
    assert_eq!(disk[4]["subtype"], "replace");
    assert_eq!(disk[4]["from"], disk[1]["uuid"]);
    assert_eq!(disk[4]["to"], disk[1]["uuid"]);
    assert_eq!(disk[4]["with"][0]["uuid"], receipt.uuid);
    // 指定当前修订读到的快照与最新视图一致；编辑前的修订 3 仍是重写前的样子。
    assert_eq!(
        uuids_of(
            &h.session
                .get_session_messages(&sid, Some(&view.revision))
                .unwrap()
        ),
        uuids_of(&view)
    );
    let past = h
        .session
        .get_session_messages(&sid, Some(&revision_id(3)))
        .unwrap();
    assert_eq!(ids_of(&past), ["a", "b", "c"]);
    assert_eq!(past.messages[1].head().uuid, b_uuid);

    // 删除首条 x：只追加一条 delete op；没有新消息，回执取 op 条目的 uuid。
    let receipt = h
        .session
        .delete_message(&sid, single("x"), None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["b", "c"]);
    assert_eq!(receipt.revision, 5);
    assert_eq!(receipt.receipt_id, "s:5");
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 6);
    assert_eq!(disk[5]["subtype"], "delete");
    assert_eq!(disk[5]["from"], disk[4]["with"][0]["uuid"]);
    assert_eq!(receipt.uuid, disk[5]["uuid"]);

    // 在首条 b 之前插入 z：只追加一条 insert op，锚点是 b。
    let receipt = h
        .session
        .insert_message(
            &sid,
            Some(MessageId("b".into())),
            vec![user_message("z", "z")],
            None,
        )
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["z", "b", "c"]);
    assert_eq!(receipt.revision, 6);
    assert_eq!(receipt.uuid, view.messages[0].head().uuid);
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 7);
    assert_eq!(disk[6]["subtype"], "insert");
    assert_eq!(disk[6]["anchor"], b_uuid);

    // 回退末条 c：只追加一条 rewind op，锚点是 c；回执取 op 条目的 uuid。
    let receipt = h
        .session
        .rewind_message(&sid, MessageId("c".into()), None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["z", "b"]);
    assert_eq!(receipt.revision, 7);
    assert_eq!(receipt.entry_seq, 7);
    assert_eq!(receipt.receipt_id, "s:7");
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 8);
    assert_eq!(disk[7]["subtype"], "rewind");
    assert_eq!(disk[7]["anchor"], c_uuid);
    assert_eq!(disk[7]["uuid"], receipt.uuid);
}

#[tokio::test]
async fn first_message_edits_keep_the_init_entry_reachable_across_reopen() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("anchored".into()),
            cwd: Some(work.clone()),
            parent_session_id: Some("p".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    // 改写首条再删掉改写结果：两条 op 依次作用在当前视图上。
    h.session
        .replace_message(&sid, single("a"), vec![user_message("x", "x")], None)
        .await
        .unwrap();
    h.session
        .delete_message(&sid, single("x"), None)
        .await
        .unwrap();
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 5); // init, a, b, replace, delete
    assert_eq!(disk[0]["subtype"], "init");
    assert_eq!(disk[3]["subtype"], "replace");
    assert_eq!(disk[4]["subtype"], "delete");
    // 销毁后重新打开：init 仍可达，工作目录与父会话从 init 恢复，而不是退回条目级 cwd。
    h.session
        .create_session(CreateSessionParams {
            session_id: Some("next".into()),
            dispose_session_id: Some(sid.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(matches!(
        h.session.get_cwd(&sid),
        Err(SessionError::NotFound)
    ));
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(plain_canonical(&work).as_path())
    );
    assert_eq!(handle.context.original_cwd, plain_canonical(&work));
    assert_eq!(
        handle
            .context
            .parent_session_id
            .as_ref()
            .map(|p| p.as_str()),
        Some("p")
    );
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["b"]
    );
    // 重新打开的会话上，首条编辑仍然锚在同一个 init 上。
    h.session
        .rewind_message(&sid, MessageId("b".into()), None)
        .await
        .unwrap();
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 6); // + rewind
    assert_eq!(disk[5]["subtype"], "rewind");
    assert_eq!(disk[5]["anchor"], disk[2]["uuid"]);
}

#[tokio::test]
async fn first_message_edits_without_an_init_entry_start_a_new_chain() {
    let h = harness();
    let sid = SessionId::from("foreign");
    h.backend.seed(
        &sid,
        vec![
            serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"hi"}]}}),
            serde_json::json!({"type":"user","uuid":"u2","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"again"}]}}),
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    // 没有 init 条目：回退首条消息仍然只追加一条 rewind op，锚在该消息 uuid 上。
    let first = h.session.get_session_messages(&sid, None).unwrap().messages[0]
        .head()
        .id
        .clone();
    h.session.rewind_message(&sid, first, None).await.unwrap();
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 3);
    assert_eq!(disk[2]["subtype"], "rewind");
    assert_eq!(disk[2]["anchor"], "u1");
    assert!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .is_empty()
    );
}

#[tokio::test]
async fn edits_reject_invalid_input_without_writing() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    let reversed = MessageRange {
        start: MessageId("b".into()),
        end: MessageId("a".into()),
    };
    // 消息内容校验对替换与插入同样生效。
    assert!(matches!(
        h.session
            .replace_message(&sid, single("a"), vec![empty_message()], None)
            .await,
        Err(ReplaceMessageError::InvalidMessage(_))
    ));
    assert!(matches!(
        h.session
            .insert_message(&sid, None, vec![empty_message()], None)
            .await,
        Err(InsertMessageError::InvalidMessage(_))
    ));
    // 区间与锚点的错误先于消息内容错误。
    assert!(matches!(
        h.session
            .replace_message(&sid, reversed.clone(), vec![empty_message()], None)
            .await,
        Err(ReplaceMessageError::InvalidRange(_))
    ));
    assert!(matches!(
        h.session
            .insert_message(
                &sid,
                Some(MessageId("nope".into())),
                vec![empty_message()],
                None
            )
            .await,
        Err(InsertMessageError::AnchorNotFound(_))
    ));
    // 修订仲裁先于一切入参校验，对每个操作都生效。
    let stale = Some(revision_id(9));
    assert!(matches!(
        h.session
            .delete_message(&sid, reversed.clone(), stale.clone())
            .await,
        Err(DeleteMessageError::Write(
            MessageWriteError::StaleRevision { .. }
        ))
    ));
    assert!(matches!(
        h.session
            .rewind_message(&sid, MessageId("nope".into()), stale.clone())
            .await,
        Err(RewindMessageError::Write(
            MessageWriteError::StaleRevision { .. }
        ))
    ));
    assert!(matches!(
        h.session
            .insert_message(&sid, None, vec![empty_message()], stale)
            .await,
        Err(InsertMessageError::Write(
            MessageWriteError::StaleRevision { .. }
        ))
    ));
    // 被拒绝的写入不落盘也不动视图。
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a", "b"]
    );
    assert_eq!(h.backend.entries(&sid).len(), 3); // init, a, b
}

#[tokio::test]
async fn edits_without_persistence_stay_in_memory() {
    let h = harness();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("mem".into()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    append(&h, &sid, "a").await;
    append(&h, &sid, "b").await;
    h.session
        .replace_message(&sid, single("a"), vec![user_message("x", "x")], None)
        .await
        .unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["x", "b"]
    );
    h.session
        .rewind_message(&sid, MessageId("b".into()), None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["x"]);
    assert_eq!(view.revision, revision_id(4));
    assert!(h.backend.entries(&sid).is_empty());
    assert!(h.backend.reachable(&sid).is_empty());
}

// ---- 销毁窗口 ----

#[tokio::test]
async fn writes_are_refused_once_the_session_is_disposed() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    // dispose 链停在转录 flush 上：会话已标记 disposed，但仍在注册表里。
    let release = Arc::new(tokio::sync::Notify::new());
    h.backend.hold_flush(release.clone());
    let disposing = tokio::spawn({
        let session = h.session.clone();
        let previous = sid.clone();
        async move {
            session
                .create_session(CreateSessionParams {
                    session_id: Some("next".into()),
                    dispose_session_id: Some(previous),
                    ..Default::default()
                })
                .await
        }
    });
    // 让出一次执行权，等 dispose 链走到 flush。
    tokio::task::yield_now().await;
    assert_eq!(h.backend.flushed(), std::slice::from_ref(&sid));
    assert!(h.session.get_cwd(&sid).is_ok());
    // 此时的写入在任何持久化之前被拒绝，而且不等会话写锁（dispose 正持有它停在 flush 上；
    // 若要等到锁才能拒绝，下面两步会超时）。
    let within = Duration::from_secs(5);
    assert!(matches!(
        tokio::time::timeout(
            within,
            h.session.append_message(&sid, user_message("b", "b"), None)
        )
        .await,
        Ok(Err(AppendMessageError::Write(
            MessageWriteError::SessionNotFound
        )))
    ));
    assert!(matches!(
        tokio::time::timeout(
            within,
            h.session.rewind_message(&sid, MessageId("a".into()), None)
        )
        .await,
        Ok(Err(RewindMessageError::Write(
            MessageWriteError::SessionNotFound
        )))
    ));
    assert_eq!(h.backend.entries(&sid).len(), 2); // init, a
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a"]);
    assert_eq!(view.revision, revision_id(1));
    // 放行 flush：dispose 完成，会话从注册表移除，新会话登记。
    release.notify_one();
    disposing.await.unwrap().unwrap();
    assert!(matches!(
        h.session.get_cwd(&sid),
        Err(SessionError::NotFound)
    ));
    assert_eq!(h.session.active_session_count(), 1);
}

// ---- 单条目写入失败 ----

#[tokio::test]
async fn failed_edits_leave_both_the_view_and_the_file_unchanged() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c", "d"] {
        append(&h, &sid, id).await;
    }
    let range = MessageRange {
        start: MessageId("b".into()),
        end: MessageId("c".into()),
    };

    // v2 的编辑只写一条 op：它没落盘时磁盘与内存都未改动。
    h.backend.fail_append(true);
    assert!(matches!(
        h.session
            .replace_message(&sid, range.clone(), vec![user_message("x", "x")], None)
            .await,
        Err(ReplaceMessageError::Write(MessageWriteError::Transcript(_)))
    ));
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b", "c", "d"]);
    assert_eq!(view.revision, revision_id(4));
    assert_eq!(h.backend.entries(&sid).len(), 5); // init, a, b, c, d

    h.backend.fail_append(false);
    h.session
        .replace_message(&sid, range, vec![user_message("x", "x")], None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "x", "d"]);
    assert_eq!(view.revision, revision_id(5));
    assert_eq!(h.backend.entries(&sid).len(), 6);
    // 截断前的修订仍是完整快照。
    assert_eq!(
        ids_of(
            &h.session
                .get_session_messages(&sid, Some(&revision_id(4)))
                .unwrap()
        ),
        ["a", "b", "c", "d"]
    );

    // 删除失败同理：视图与文件都不变。
    h.backend.fail_append(true);
    assert!(matches!(
        h.session.delete_message(&sid, single("x"), None).await,
        Err(DeleteMessageError::Write(MessageWriteError::Transcript(_)))
    ));
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "x", "d"]);
    assert_eq!(view.revision, revision_id(5));
    assert_eq!(h.backend.entries(&sid).len(), 6);
}

// ---- 关闭、工作目录与重置 ----

/// 让会话的关闭停在途中：spawn 一次 `close_session`，并让 dispose 链停在转录 flush 上。
/// 返回时（让出一次执行权后）会话已标记 `disposed`、仍在注册表里；放行 `release` 后关闭才完成。
async fn close_in_flight(
    h: &Harness,
    sid: &SessionId,
) -> (
    tokio::task::JoinHandle<Result<CloseReport, SessionError>>,
    Arc<tokio::sync::Notify>,
) {
    // 关闭链的 flush 只对已落盘的会话发生：会话还没有转录时先写一条消息把它落盘。
    if h.backend.entries(sid).is_empty() {
        append(h, sid, "a").await;
    }
    let release = Arc::new(tokio::sync::Notify::new());
    h.backend.hold_flush(release.clone());
    let closing = tokio::spawn({
        let session = h.session.clone();
        let sid = sid.clone();
        async move { session.close_session(&sid, None).await }
    });
    // 让出一次执行权，等 dispose 链走到 flush。
    tokio::task::yield_now().await;
    assert_eq!(h.backend.flushed(), std::slice::from_ref(sid));
    (closing, release)
}

#[tokio::test]
async fn cwd_accessors_read_and_update_the_registry() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    assert!(matches!(
        h.session.get_cwd(&"ghost".into()),
        Err(SessionError::NotFound)
    ));
    assert!(matches!(
        h.session.change_cwd(&"ghost".into(), PathBuf::from("/x")),
        Err(SessionError::NotFound)
    ));
    let previous = h.session.change_cwd(&sid, PathBuf::from("/new")).unwrap();
    assert_eq!(previous, std::env::current_dir().unwrap());
    assert_eq!(h.session.get_cwd(&sid).unwrap(), Path::new("/new"));
}

#[tokio::test]
async fn change_cwd_keeps_the_original_directory_and_moves_the_project() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    h.session.change_cwd(&sid, PathBuf::from("/new")).unwrap();
    // 原目录不变；当前工作目录与项目目录（数据所在目录）一起更新（`cd` 会迁移转录）。
    let reopened = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(reopened.generation, created.generation);
    assert_eq!(
        reopened.context.workspace.cwd.as_deref(),
        Some(Path::new("/new"))
    );
    assert_eq!(reopened.context.original_cwd, created.context.original_cwd);
    assert_eq!(
        reopened.context.session_project_dir,
        h._dir
            .path()
            .join("projects")
            .join(sanitize_path(Path::new("/new"))),
        "项目目录与当前工作目录一起更新"
    );
    append(&h, &sid, "a").await;
    assert_eq!(h.backend.entries(&sid).last().unwrap()["cwd"], "/new");
}

#[tokio::test]
async fn close_session_disposes_and_emits_closed() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    let report = h.session.close_session(&sid, None).await.unwrap();
    assert!(report.disposed);
    assert_eq!(report.hooks_elapsed, None);
    assert!(report.mcp_disconnect_failures.is_empty() && report.skipped_resources.is_empty());
    // 空会话没有可 flush 的内容：关闭不把它的转录建出来。
    assert!(h.backend.flushed().is_empty());
    assert!(
        matches!(h.sink.events.lock().unwrap().as_slice(), [_, RecordedEvent::Closed(event_session, p)] if *event_session == sid)
    );
    assert_eq!(h.session.active_session_count(), 0);
    // 空会话关闭后不复存在：磁盘上没有转录，重新打开就是 NotFound。
    assert!(matches!(
        h.session.open_session(&sid, None, None).await,
        Err(SessionError::NotFound)
    ));
    assert!(matches!(
        h.session.get_cwd(&sid),
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn close_session_reports_unknown_sessions() {
    let h = harness();
    assert!(matches!(
        h.session.close_session(&"ghost".into(), None).await,
        Err(SessionError::NotFound)
    ));
    assert!(h.sink.events.lock().unwrap().is_empty());
    assert!(h.backend.flushed().is_empty());
}

/// 从未落盘的会话可以直接删除：没有转录可删，也不留下待落盘登记。
#[tokio::test]
async fn deleting_an_unmaterialized_session_succeeds_without_a_transcript() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    h.session.delete_session(&sid).await.unwrap();
    assert_eq!(h.session.active_session_count(), 0);
    assert!(h.backend.entries(&sid).is_empty());
    assert!(h.backend.created().is_empty());
    assert!(matches!(
        h.session.get_session(&sid).await,
        Err(SessionError::NotFound)
    ));
    // 同一个 ID 可以重新创建，且仍然是「先登记、第一次写入才落盘」。
    let handle = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(sid.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(handle.context.session_id, sid);
    append(&h, &sid, "a").await;
    assert_eq!(h.backend.entries(&sid)[0]["subtype"], "init");
}

#[tokio::test]
async fn close_session_waits_for_a_write_already_past_its_relookup() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    // 第二条消息的写入停在持久化里（条目已落盘、尚未返回），它持有会话写锁。
    let land = Arc::new(tokio::sync::Notify::new());
    h.backend.hold_append(land.clone());
    let writing = tokio::spawn({
        let session = h.session.clone();
        let sid = sid.clone();
        async move {
            session
                .append_message(&sid, user_message("b", "b"), None)
                .await
        }
    });
    tokio::task::yield_now().await;
    assert_eq!(h.backend.entries(&sid).len(), 3); // init, a, b
    assert!(h.backend.flushed().is_empty());

    let closing = tokio::spawn({
        let session = h.session.clone();
        let sid = sid.clone();
        async move { session.close_session(&sid, None).await }
    });
    tokio::task::yield_now().await;
    // 关闭在等那条写入放行：此前既不 flush、不从注册表移除，也不发射 closed。
    assert!(h.backend.flushed().is_empty());
    assert!(h.session.get_cwd(&sid).is_ok());
    assert!(
        h.sink
            .events
            .lock()
            .unwrap()
            .iter()
            .all(|event| { !matches!(event, RecordedEvent::Closed(..)) })
    );

    // 放行那条写入：它照常完成并推进视图，关闭随后才 flush、移除并发射 closed。
    land.notify_one();
    let receipt = writing.await.unwrap().unwrap();
    assert_eq!(receipt.revision, 2);
    let report = closing.await.unwrap().unwrap();
    assert!(report.disposed);
    assert_eq!(h.backend.flushed(), std::slice::from_ref(&sid));
    assert_eq!(h.backend.entries(&sid).len(), 3);
    assert_eq!(h.session.active_session_count(), 0);
    // 追加的两条消息各发布一次 message/created，随后才是 closed。
    assert!(matches!(
        h.sink.events.lock().unwrap().as_slice(),
        [
            _,
            RecordedEvent::MessageCreated(..),
            RecordedEvent::MessageCreated(..),
            RecordedEvent::Closed(event_session, p)
        ] if *event_session == sid
    ));
}

#[tokio::test]
async fn open_session_during_dispose_reports_not_found() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    let (closing, release) = close_in_flight(&h, &sid).await;
    // 已进入销毁流程的条目不交出句柄：与它被移除之后再打开的结果一致，也不重发事件。
    assert!(matches!(
        h.session.open_session(&sid, None, None).await,
        Err(SessionError::NotFound)
    ));
    assert!(matches!(
        h.sink.events.lock().unwrap().as_slice(),
        [
            RecordedEvent::Created(..),
            RecordedEvent::MessageCreated(..)
        ]
    ));
    release.notify_one();
    assert!(closing.await.unwrap().unwrap().disposed);
}

#[tokio::test]
async fn repeated_closes_dispose_once() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    let (closing, release) = close_in_flight(&h, &sid).await;
    // 第一个关闭停在 flush 上时再来一次：会话已在销毁流程中，这次不再 dispose，也不重复 flush。
    let again = h.session.close_session(&sid, None).await.unwrap();
    assert!(!again.disposed);
    assert_eq!(h.backend.flushed(), std::slice::from_ref(&sid));
    release.notify_one();
    assert!(closing.await.unwrap().unwrap().disposed);
    let events = h.sink.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, RecordedEvent::Closed(event_session, p) if *event_session == sid))
            .count(),
        1
    );
    assert_eq!(h.backend.flushed(), std::slice::from_ref(&sid));
}

/// 以给定 ID 创建挂在 `parent` 下的子代理会话。
async fn create_child(h: &Harness, id: &str, parent: &SessionId) -> SessionId {
    h.session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from(id)),
            parent_session_id: Some(parent.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id
}

/// 录下来的 `session-management/session/next/closed` 事件顺序与原因。
fn closed_events(h: &Harness) -> Vec<(SessionId, SessionCloseReason)> {
    h.sink
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            RecordedEvent::Closed(session_id, payload) => {
                Some((session_id.clone(), payload.reason))
            }
            _ => None,
        })
        .collect()
}

/// 关闭父会话连带关闭全部下级：先更深的下级、再直接下级、最后是父会话，无关会话不受影响。
#[tokio::test]
async fn closing_a_session_also_closes_its_descendants() {
    let h = harness();
    let parent = create(&h, Some("parent")).await.context.session_id;
    let child = create_child(&h, "child", &parent).await;
    let grandchild = create_child(&h, "grandchild", &child).await;
    let unrelated = create(&h, Some("unrelated")).await.context.session_id;

    assert!(
        h.session
            .close_session(&parent, None)
            .await
            .unwrap()
            .disposed
    );
    // 三个会话都撤出注册表，只剩无关的那个。
    assert_eq!(h.session.active_session_count(), 1);
    assert_eq!(
        closed_events(&h)
            .into_iter()
            .map(|(session_id, _)| session_id)
            .collect::<Vec<_>>(),
        vec![grandchild, child, parent]
    );
    // 无关会话仍可读到自己的消息视图（没有被连带销毁）。
    append(&h, &unrelated, "a").await;
}

/// 下级沿用父会话的关闭原因：不另造「父会话关闭」这类原因。
#[tokio::test]
async fn descendants_close_with_the_parents_reason() {
    let h = harness();
    let parent = create(&h, Some("parent")).await.context.session_id;
    let child = create_child(&h, "child", &parent).await;

    h.session
        .close_session(&parent, Some(SessionCloseReason::Switch))
        .await
        .unwrap();
    assert_eq!(
        closed_events(&h),
        vec![
            (child, SessionCloseReason::Switch),
            (parent, SessionCloseReason::Switch)
        ]
    );
}

/// 关闭通知带上父会话与形态：条目在发事件前已移除，订阅方只能从载荷拿到这条事实。
#[tokio::test]
async fn closing_a_child_reports_its_parent_in_the_closed_event() {
    let h = harness();
    let parent = create(&h, Some("parent")).await.context.session_id;
    let child = create_child(&h, "child", &parent).await;

    h.session.close_session(&parent, None).await.unwrap();
    let closed = h
        .sink
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            RecordedEvent::Closed(session_id, payload) if *session_id == child => {
                Some((payload.parent_session_id.clone(), payload.parent_type))
            }
            _ => None,
        });
    assert_eq!(
        closed,
        Some((Some(parent.clone()), Some(ParentType::Parent))),
        "closed 事件带父会话与形态"
    );
}

/// 删除通知带删除前的父子关系：转录与元数据都已移除，订阅方清理下级记录只能看它。
#[tokio::test]
async fn deleting_a_child_reports_its_parent_in_the_deleted_event() {
    let h = harness();
    let parent = create(&h, Some("parent")).await.context.session_id;
    let child = create_child(&h, "child", &parent).await;

    h.session.delete_session(&child).await.unwrap();
    let deleted = h
        .sink
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            RecordedEvent::Deleted(session_id, payload) if *session_id == child => {
                Some((payload.parent_session_id.clone(), payload.parent_type))
            }
            _ => None,
        });
    assert_eq!(
        deleted,
        Some((Some(parent.clone()), Some(ParentType::Parent))),
        "deleted 事件带父会话与形态"
    );
}

/// 重复关闭不重复销毁下级：第二次关闭不重发 `closed`，也不重复 flush 下级的转录。
#[tokio::test]
async fn closing_twice_does_not_redeliver_child_closes() {
    let h = harness();
    let parent = create(&h, Some("parent")).await.context.session_id;
    let child = create_child(&h, "child", &parent).await;
    // 关闭链的 flush 只对已落盘的会话发生：两个会话各写一条消息。
    append(&h, &parent, "p").await;
    append(&h, &child, "c").await;

    assert!(
        h.session
            .close_session(&parent, None)
            .await
            .unwrap()
            .disposed
    );
    let flushed = h.backend.flushed();
    assert_eq!(
        flushed,
        vec![child, parent.clone()],
        "子会话先 flush，父会话最后"
    );
    let events = closed_events(&h).len();

    // 已经关闭完成的会话再关闭一次：按未登记处理（与变更前一致），不重发 closed、不重复 flush。
    assert!(matches!(
        h.session.close_session(&parent, None).await,
        Err(SessionError::NotFound)
    ));
    assert_eq!(closed_events(&h).len(), events);
    assert_eq!(h.backend.flushed(), flushed);
}

/// 切换场景（`dispose_session_id`）同样连带关闭旧会话的下级。
#[tokio::test]
async fn switching_away_closes_the_previous_session_and_its_children() {
    let h = harness();
    let previous = create(&h, Some("previous")).await.context.session_id;
    let child = create_child(&h, "child", &previous).await;

    let next = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some(SessionId::from("next")),
            dispose_session_id: Some(previous.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(next.context.session_id.as_str(), "next");
    assert_eq!(h.session.active_session_count(), 1);
    assert_eq!(
        closed_events(&h)
            .into_iter()
            .map(|(session_id, _)| session_id)
            .collect::<Vec<_>>(),
        vec![child, previous]
    );
}

#[tokio::test]
async fn open_session_after_close_restores_the_edited_view() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c", "d"] {
        append(&h, &sid, id).await;
    }
    let d_uuid = h.session.get_session_messages(&sid, None).unwrap().messages[3]
        .head()
        .uuid
        .clone();
    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: MessageId("b".into()),
                end: MessageId("c".into()),
            },
            vec![user_message("x", "x")],
            None,
        )
        .await
        .unwrap();
    h.session.close_session(&sid, None).await.unwrap();

    // 重新打开：重放 op 得到编辑后的视图，d 的 uuid 与关闭前一致。
    let handle = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        handle.context.workspace.cwd.as_deref(),
        Some(plain_canonical(&std::env::current_dir().unwrap()).as_path())
    );
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "x", "d"]);
    assert_eq!(view.messages[2].head().uuid, d_uuid);
    assert_eq!(h.backend.entries(&sid).len(), 6); // init, a, b, c, d, op

    // 回退 x 之后再次关闭、打开：视图停在 a。
    h.session
        .rewind_message(&sid, MessageId("x".into()), None)
        .await
        .unwrap();
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a"]
    );
    assert_eq!(h.backend.flushed(), [sid.clone(), sid]);
}

#[tokio::test]
async fn reset_messages_clears_the_view_and_keeps_identity() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    let info = h.session.reset_messages(&sid).await.unwrap();
    assert_eq!(info.id, sid);
    assert_eq!(info.project_id, "default");
    assert!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .is_empty()
    );
    // 只追加一条无锚点的 rewind op：init 与内容条目原样留在盘上。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 4); // init, a, b, op
    assert_eq!(disk[3]["subtype"], "rewind");
    assert!(disk[3].get("anchor").is_none());
    assert_eq!(
        h.session.get_session_messages(&sid, None).unwrap().revision,
        revision_id(3)
    );
    // 会话身份不变：仍是同一个登记；关闭后重新打开，init 仍可达，工作目录从它恢复。
    assert_eq!(
        h.session
            .open_session(&sid, None, None)
            .await
            .unwrap()
            .generation,
        created.generation
    );
    h.session.close_session(&sid, None).await.unwrap();
    let reopened = h.session.open_session(&sid, None, None).await.unwrap();
    assert_eq!(reopened.context.workspace, created.context.workspace);
    assert_eq!(reopened.context.original_cwd, created.context.original_cwd);
    assert!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .is_empty()
    );
}

#[tokio::test]
async fn reset_messages_without_an_init_entry_still_clears_the_view() {
    let h = harness();
    let sid = SessionId::from("foreign");
    h.backend.seed(
        &sid,
        vec![
            serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"hi"}]}}),
            serde_json::json!({"type":"user","uuid":"u2","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"again"}]}}),
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    h.session.reset_messages(&sid).await.unwrap();
    assert!(
        h.session
            .get_session_messages(&sid, None)
            .unwrap()
            .messages
            .is_empty()
    );
    // 只追加一条无锚点的 rewind op。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 3);
    assert_eq!(disk[2]["subtype"], "rewind");
    assert!(disk[2].get("anchor").is_none());
}

#[tokio::test]
async fn reset_messages_reports_the_session_and_the_time_of_the_boundary() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("s".into()),
            cwd: Some(work.clone()),
            parent_session_id: Some("p".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    append(&h, &sid, "a").await;
    let info = h.session.reset_messages(&sid).await.unwrap();
    assert_eq!(info.id, sid);
    assert_eq!(info.directory, work);
    assert_eq!(info.parent_id.as_ref().map(|p| p.as_str()), Some("p"));
    assert_eq!(info.version.as_deref(), Some(APP_VERSION));
    assert_eq!(info.time.archived, None);
    // created 是登记时刻（时钟的第一次读数），updated 是本次重置的时刻，晚于登记。
    let (created, updated) = (info.time.created.unwrap(), info.time.updated.unwrap());
    assert_eq!(created, 1_735_670_000_000);
    assert!(updated > created);
    // updated 与清空操作的写入戳出自同一次时钟读数。
    let disk = h.backend.entries(&sid);
    let clear = disk.last().unwrap();
    assert_eq!(clear["subtype"], "rewind");
    assert_eq!(clear["timestamp"], iso_from_ms(updated));
}

#[tokio::test]
async fn reset_messages_without_persistence_clears_the_view_in_memory() {
    let h = harness();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("mem".into()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    for id in ["a", "b"] {
        append(&h, &sid, id).await;
    }
    h.session.reset_messages(&sid).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert!(view.messages.is_empty());
    assert_eq!(view.revision, revision_id(3));
    assert!(h.backend.entries(&sid).is_empty());
    // 重置后的新消息从空视图开始。
    append(&h, &sid, "c").await;
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["c"]
    );
}

#[tokio::test]
async fn reset_messages_reports_unknown_sessions_and_write_failures() {
    let h = harness();
    assert!(matches!(
        h.session.reset_messages(&"ghost".into()).await,
        Err(ResetMessagesError(MessageWriteError::SessionNotFound))
    ));
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    h.backend.fail_append(true);
    assert!(matches!(
        h.session.reset_messages(&sid).await,
        Err(ResetMessagesError(MessageWriteError::Transcript(_)))
    ));
    // 边界没有落盘：视图、修订与转录都不变。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a"]);
    assert_eq!(view.revision, revision_id(1));
    assert_eq!(h.backend.entries(&sid).len(), 2); // init, a
}

#[tokio::test]
async fn writes_in_the_dispose_window_are_refused_without_waiting_for_the_lock() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    let (closing, release) = close_in_flight(&h, &sid).await;
    // dispose 此刻持有会话写锁停在 flush 上：后到的写入与重置不等锁，立即被拒绝
    // （等到锁才能拒绝的话，下面两步会一直等到超时）。
    let within = Duration::from_secs(5);
    assert!(matches!(
        tokio::time::timeout(
            within,
            h.session.append_message(&sid, user_message("b", "b"), None)
        )
        .await,
        Ok(Err(AppendMessageError::Write(
            MessageWriteError::SessionNotFound
        )))
    ));
    assert!(matches!(
        tokio::time::timeout(within, h.session.reset_messages(&sid)).await,
        Ok(Err(ResetMessagesError(MessageWriteError::SessionNotFound)))
    ));
    assert_eq!(h.backend.entries(&sid).len(), 2); // init, a：没有写入任何条目
    release.notify_one();
    assert!(closing.await.unwrap().unwrap().disposed);
}

// ---- 查询、导出与跨项目恢复判定 ----

/// 以读取形态种下一个未登记的会话：init 条目（目录 `cwd`、默认权限模式、无父会话）加上带投影
/// 信封的 user 条目（`messages` 为 `(消息 id, 文本)`），修改时间设为 `updated_at`；返回会话 ID。
fn seed_session(
    h: &Harness,
    id: &str,
    cwd: &str,
    updated_at: u64,
    messages: &[(&str, &str)],
) -> SessionId {
    let sid = SessionId::from(id);
    let mut entries = vec![init_on_disk(&sid, cwd, PermissionMode::Default, None)];
    entries.extend(
        messages
            .iter()
            .map(|(id, text)| envelope_entry(&sid, id, text)),
    );
    h.backend.seed(&sid, entries);
    h.backend.touch(&sid, updated_at);
    if let Some((_, text)) = messages.first() {
        h.meta.insert(&sid, "first_prompt", json!(text));
    }
    sid
}

/// 像 [`seed_session`] 一样种下会话，但 init 条目记录了工作区 ID。
fn seed_session_in_workspace(
    h: &Harness,
    id: &str,
    cwd: &str,
    workspace_id: &WorkspaceId,
    updated_at: u64,
) -> SessionId {
    let sid = SessionId::from(id);
    let EntryInput::SessionInit(init) = init_entry(
        &sid,
        Path::new(cwd),
        PermissionMode::Default,
        Some(workspace_id),
        None,
        None,
        "2026-12-01T00:00:00.000Z",
    ) else {
        unreachable!("init_entry always builds a session init entry")
    };
    h.backend.seed(
        &sid,
        vec![
            lift(
                &sid,
                "init-uuid",
                entry_value(EntryInput::SessionInit(init)),
            ),
            envelope_entry(&sid, "msg-1", "team"),
        ],
    );
    h.backend.touch(&sid, updated_at);
    h.meta.insert(&sid, "first_prompt", json!("team"));
    sid
}

/// 会话响应列表里各会话的 ID。
fn listed_ids(sessions: &[SessionResponse]) -> Vec<String> {
    sessions
        .iter()
        .map(|response| response.info.id.as_str().to_owned())
        .collect()
}

/// 以给定参数列出会话，返回各会话的 ID。
async fn listed(h: &Harness, params: ListSessionsParams) -> Vec<String> {
    listed_ids(&h.session.list_sessions(params).await.unwrap())
}

/// 以关键词搜索列出会话，返回各会话的 ID。
async fn searched(h: &Harness, query: &str) -> Vec<String> {
    listed(
        h,
        ListSessionsParams {
            search: Some(query.to_owned()),
            ..Default::default()
        },
    )
    .await
}

/// 目录的规范路径的**普通写法**：`canonicalize()` 在 Windows 上给出 verbatim 路径
/// （盘符路径带 `\\?\` 前缀，UNC 路径带 `\\?\UNC\`），`cmd` 的 `cd` 不认它；这里去掉前缀，
/// 作为跨项目恢复判定返回值的独立对照（不复用被测代码）。
fn plain_canonical(path: &Path) -> PathBuf {
    let text = path.canonicalize().unwrap().to_string_lossy().into_owned();
    let plain = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    };
    PathBuf::from(plain)
}

#[tokio::test]
async fn list_sessions_filters_sorts_and_paginates() {
    let h = harness();
    let a1 = seed_session(&h, "a1", "/proj-a", 300, &[("msg-1", "one")]);
    let a2 = seed_session(&h, "a2", "/proj-a", 100, &[("msg-1", "two")]);
    seed_session(&h, "b1", "/proj-b", 200, &[("msg-1", "three")]);
    h.meta.insert(&a1, "tag", json!("archived"));
    h.meta.insert(&a2, "custom_title", json!("Fix login"));
    let ids = listed_ids;
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams::default())
            .await
            .unwrap()),
        ["b1", "a2"]
    );
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams {
                include_archived: Some(true),
                ..Default::default()
            })
            .await
            .unwrap()),
        ["a1", "b1", "a2"]
    );
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams {
                directory: Some(PathBuf::from("/proj-a")),
                ..Default::default()
            })
            .await
            .unwrap()),
        ["a2"]
    );
    // All 忽略 directory，但仍过滤归档
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams {
                scope: Some(SessionScope::All),
                directory: Some(PathBuf::from("/proj-a")),
                ..Default::default()
            })
            .await
            .unwrap()),
        ["b1", "a2"]
    );
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams {
                search: Some("fix LOGIN".into()),
                ..Default::default()
            })
            .await
            .unwrap()),
        ["a2"]
    );
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams {
                search: Some("three".into()),
                ..Default::default()
            })
            .await
            .unwrap()),
        ["b1"]
    );
    assert_eq!(
        ids(&h
            .session
            .list_sessions(ListSessionsParams {
                start: Some(150),
                end: Some(250),
                ..Default::default()
            })
            .await
            .unwrap()),
        ["b1"]
    );
    let page = h
        .session
        .list_sessions(ListSessionsParams {
            include_archived: Some(true),
            limit: Some(1),
            offset: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ids(&page), ["b1"]);
    let a2_row = &h
        .session
        .list_sessions(ListSessionsParams::default())
        .await
        .unwrap()[1];
    assert_eq!(a2_row.title.as_deref(), Some("Fix login"));
    assert_eq!(a2_row.info.directory, Path::new("/proj-a"));
    assert_eq!(a2_row.message_count, Some(1));
    assert!(a2_row.file_size.unwrap() > 0);
}

#[tokio::test]
async fn list_sessions_keeps_only_root_sessions_when_roots_is_set() {
    let h = harness();
    let root = seed_session(&h, "root", "/proj", 200, &[("msg-1", "root")]);
    seed_child_session(&h, "child", "/proj", &root, 300);
    assert_eq!(
        listed(
            &h,
            ListSessionsParams {
                roots: Some(true),
                ..Default::default()
            }
        )
        .await,
        ["root"],
        "只有没有父会话的会话能作为根会话"
    );
    assert_eq!(
        listed(
            &h,
            ListSessionsParams {
                roots: Some(false),
                ..Default::default()
            }
        )
        .await,
        ["child", "root"],
        "roots=false 不过滤"
    );
    assert_eq!(
        h.session.get_session(&root).await.unwrap().info.parent_id,
        None
    );
}

#[tokio::test]
async fn list_sessions_matches_the_directory_and_its_descendants_through_path() {
    let h = harness();
    let root = h._dir.path().to_path_buf();
    let nested = root.join("crates").join("session");
    std::fs::create_dir_all(&nested).unwrap();
    seed_session(&h, "top", &root.to_string_lossy(), 100, &[("msg-1", "top")]);
    seed_session(
        &h,
        "nested",
        &nested.to_string_lossy(),
        200,
        &[("msg-1", "nested")],
    );
    let at_root = listed(
        &h,
        ListSessionsParams {
            path: Some(root.clone()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(at_root, ["nested", "top"], "前缀包含子目录");
    let at_nested = listed(
        &h,
        ListSessionsParams {
            path: Some(nested.clone()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(at_nested, ["nested"], "只匹配该目录及其下");
}

#[tokio::test]
async fn list_sessions_excludes_team_sessions_on_request() {
    let h = harness();
    seed_session(&h, "plain", "/proj", 100, &[("msg-1", "plain")]);
    let member = seed_session(&h, "member", "/proj", 200, &[("msg-1", "member")]);
    h.meta.insert_with_plugin(
        &member,
        "codeagent.team",
        "membership",
        json!({"team": "t"}),
    );
    assert_eq!(
        listed(
            &h,
            ListSessionsParams {
                exclude_team: Some(true),
                ..Default::default()
            }
        )
        .await,
        ["plain"]
    );
    assert_eq!(
        listed(&h, ListSessionsParams::default()).await,
        ["member", "plain"],
        "缺省包含团队会话"
    );
}

#[tokio::test]
async fn list_sessions_includes_the_worktrees_of_the_directory_on_request() {
    let h = harness();
    let main = h._dir.path().join("repo");
    let linked = h._dir.path().join("repo-worktree");
    main_checkout(&main);
    linked_worktree(&main, &linked, "agent-a1");
    seed_session(
        &h,
        "main",
        &main.to_string_lossy(),
        100,
        &[("msg-1", "main")],
    );
    seed_session(
        &h,
        "linked",
        &linked.to_string_lossy(),
        200,
        &[("msg-1", "linked")],
    );
    let with_worktrees = listed(
        &h,
        ListSessionsParams {
            directory: Some(main.clone()),
            include_worktrees: Some(true),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(with_worktrees, ["linked", "main"]);
    let without = listed(
        &h,
        ListSessionsParams {
            directory: Some(main.clone()),
            include_worktrees: Some(false),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(without, ["main"], "不打开时只匹配目录本身");
    // 不是 git 仓库的目录：不展开，也不报错。
    let plain = listed(
        &h,
        ListSessionsParams {
            directory: Some(PathBuf::from("/proj")),
            include_worktrees: Some(true),
            ..Default::default()
        },
    )
    .await;
    assert!(plain.is_empty(), "{plain:?}");
}

/// 像 [`seed_session`] 一样种下会话，但 init 条目记录父会话。
fn seed_child_session(
    h: &Harness,
    id: &str,
    cwd: &str,
    parent: &SessionId,
    updated_at: u64,
) -> SessionId {
    let sid = SessionId::from(id);
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, cwd, PermissionMode::Default, Some(parent)),
            envelope_entry(&sid, "msg-1", "child"),
        ],
    );
    h.backend.touch(&sid, updated_at);
    h.meta.insert(&sid, "first_prompt", json!("child"));
    sid
}

/// 在 `root` 下造一个主检出的最小落盘布局：`<root>/.git/worktrees/`。
fn main_checkout(root: &Path) {
    std::fs::create_dir_all(root.join(".git").join("worktrees")).unwrap();
}

/// 在 `worktree` 下造一个 linked worktree 的 `.git` 文件，并在主检出的工作树名单里登记它。
fn linked_worktree(main: &Path, worktree: &Path, name: &str) {
    std::fs::create_dir_all(worktree).unwrap();
    let entry = main.join(".git").join("worktrees").join(name);
    std::fs::create_dir_all(&entry).unwrap();
    let git_file = worktree.join(".git");
    std::fs::write(&git_file, format!("gitdir: {}\n", entry.display())).unwrap();
    std::fs::write(entry.join("gitdir"), format!("{}\n", git_file.display())).unwrap();
}

#[tokio::test]
async fn get_session_assembles_the_title_fallback_chain_and_metadata() {
    let h = harness();
    let custom = seed_session(&h, "custom", "/p", 1, &[("msg-1", "body")]);
    h.meta.insert(&custom, "custom_title", json!("Fix login"));
    let placeholder = seed_session(&h, "placeholder", "/p", 2, &[("msg-1", "body")]);
    h.meta
        .insert(&placeholder, "custom_title", json!("untitled: draft"));
    h.meta.insert(&placeholder, "ai_title", json!("AI title"));
    let prompt = seed_session(&h, "prompt", "/p", 3, &[("msg-1", "first prompt")]);
    let bare = seed_session(&h, "bare", "/p", 4, &[]);
    assert_eq!(
        h.session
            .get_session(&custom)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("Fix login")
    );
    assert_eq!(
        h.session
            .get_session(&placeholder)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("AI title")
    );
    assert_eq!(
        h.session
            .get_session(&prompt)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("first prompt")
    );
    assert_eq!(
        h.session.get_session(&bare).await.unwrap().title.as_deref(),
        Some("(session)")
    );
    h.meta.insert(&custom, "tag", json!("work"));
    assert_eq!(
        h.session.get_session(&custom).await.unwrap().tag.as_deref(),
        Some("work")
    );
    assert!(matches!(
        h.session.get_session(&"ghost".into()).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn export_session_writes_a_new_text_file_in_the_session_directory() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let sid = create_in(&h, Some("export"), &work)
        .await
        .context
        .session_id;
    append(&h, &sid, "a").await;
    append(&h, &sid, "b").await;
    h.meta.insert(&sid, "custom_title", json!("Fix login"));
    let result = h.session.export_session(&sid, None).await.unwrap();
    assert_eq!(result.filename, "Fix login.txt");
    assert_eq!(result.file_path, work.join("Fix login.txt"));
    assert_eq!(result.message_count, 2);
    let text = std::fs::read_to_string(&result.file_path).unwrap();
    assert!(text.starts_with("# codeagent session export\nsession: export\ncwd: "));
    assert_eq!(text.matches("## [").count(), 2);
    assert_eq!(result.byte_size, text.len() as u64);
    assert!(matches!(
        h.session.export_session(&sid, None).await,
        Err(SessionError::FileAlreadyExists(path)) if path == result.file_path
    ));
    assert_eq!(
        h.session
            .export_session(&sid, Some("out"))
            .await
            .unwrap()
            .filename,
        "out.txt"
    );
    assert!(matches!(
        h.session.export_session(&"ghost".into(), None).await,
        Err(SessionError::NotFound)
    ));
    let empty = seed_session(&h, "empty", "/p", 1, &[]);
    assert!(matches!(
        h.session.export_session(&empty, None).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn check_cross_project_resume_compares_the_recorded_directory() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let sid = create_in(&h, Some("cp"), &work).await.context.session_id;
    assert_eq!(
        h.session.check_cross_project_resume(&sid, &work).unwrap(),
        CrossProjectResumeResult::SameProject
    );
    let other = h._dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let work_plain = plain_canonical(&work);
    let CrossProjectResumeResult::DifferentProject {
        directory,
        resume_command,
    } = h.session.check_cross_project_resume(&sid, &other).unwrap()
    else {
        panic!("another directory is a different project")
    };
    // 返回的是去掉 Windows verbatim 前缀的原目录：仍是同一个目录，但 `cmd` 能直接 `cd` 进去。
    assert_eq!(directory, work_plain);
    assert!(!directory.to_string_lossy().starts_with(r"\\?\"));
    assert_eq!(
        directory.canonicalize().unwrap(),
        work.canonicalize().unwrap()
    );
    assert_eq!(
        resume_command,
        format!("cd {}\ncodeagent --sessions cp", work_plain.display())
    );
    let seeded = seed_session(&h, "seeded", "/p", 1, &[]);
    assert!(matches!(
        h.session
            .check_cross_project_resume(&seeded, Path::new("/p")),
        Ok(CrossProjectResumeResult::SameProject)
    ));
    assert!(matches!(
        h.session
            .check_cross_project_resume(&"ghost".into(), &other),
        Err(SessionError::NotFound)
    ));
}

// ---- 以下补充测试覆盖上面 4 个简报用例没有走到的查询与导出分支 ----

#[tokio::test]
async fn export_session_without_persistence_is_refused() {
    let h = harness();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("ephemeral".into()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    append(&h, &sid, "a").await;
    assert!(matches!(
        h.session.export_session(&sid, None).await,
        Err(SessionError::PersistenceDisabled)
    ));
}

#[tokio::test]
async fn list_sessions_defaults_the_project_directory_and_filters_by_workspace() {
    let h = harness();
    let current = std::env::current_dir().unwrap();
    let here = seed_session(
        &h,
        "here",
        &current.to_string_lossy(),
        1,
        &[("msg-1", "here")],
    );
    let elsewhere = seed_session(&h, "elsewhere", "/elsewhere", 2, &[("msg-1", "there")]);
    let team = WorkspaceId::from("team-a");
    let grouped = seed_session_in_workspace(&h, "grouped", "/elsewhere", &team, 3);
    // scope = Project 而未给 directory：按当前目录过滤。
    assert_eq!(
        listed(
            &h,
            ListSessionsParams {
                scope: Some(SessionScope::Project),
                ..Default::default()
            }
        )
        .await,
        [here.as_str()]
    );
    // 未指定 scope 与 directory：不过滤目录。
    assert_eq!(
        listed(&h, ListSessionsParams::default()).await,
        [grouped.as_str(), elsewhere.as_str(), here.as_str()]
    );
    // workspace_id 等于 init 条目记录的工作区。
    assert_eq!(
        listed(
            &h,
            ListSessionsParams {
                workspace_id: Some(team.clone()),
                ..Default::default()
            }
        )
        .await,
        [grouped.as_str()]
    );
    assert!(
        listed(
            &h,
            ListSessionsParams {
                workspace_id: Some(WorkspaceId::from("team-b")),
                ..Default::default()
            }
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn list_sessions_reports_a_failed_transcript_scan() {
    let h = harness();
    seed_session(&h, "s", "/p", 1, &[("msg-1", "one")]);
    h.backend.fail_list(true);
    assert!(matches!(
        h.session.list_sessions(ListSessionsParams::default()).await,
        Err(SessionError::Transcript(_))
    ));
}

/// 没有标题的会话（既没有自定义/AI 标题，也没有首条 prompt）不列出：只有 init 条目的空会话、
/// 以及任何用户消息都没有的会话都属于这一类；有一条用户消息或者一个标题就照常列出。
#[tokio::test]
async fn list_sessions_hides_sessions_without_a_title() {
    let h = harness();
    // 外来会话：磁盘上只有 init 条目，没有任何消息。
    let bare = seed_session(&h, "bare", "/p", 100, &[]);
    // 只有自定义标题的空会话：标题本身就是有效信息，照常列出。
    let titled = seed_session(&h, "titled", "/p", 200, &[]);
    h.meta.insert(&titled, "custom_title", json!("Named"));
    // 有一条用户消息：标题回退到首条 prompt。
    seed_session(&h, "chatted", "/p", 300, &[("msg-1", "hello")]);
    // 新建但一条消息都没发的会话不落盘，自然也不在列表里。
    let pending = create(&h, Some("pending")).await.context.session_id;

    assert_eq!(
        listed(&h, ListSessionsParams::default()).await,
        ["chatted", "titled"]
    );
    // 空会话不占分页名额：一页一条时先看到最新的、再看到下一条，夹在中间的它不被数进去。
    let first = h
        .session
        .list_sessions(ListSessionsParams {
            limit: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_ids(&first), ["chatted"]);
    let second = h
        .session
        .list_sessions(ListSessionsParams {
            limit: Some(1),
            offset: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_ids(&second), ["titled"]);
    // 按 ID 查询不受影响。
    assert_eq!(
        h.session.get_session(&bare).await.unwrap().title.as_deref(),
        Some("(session)")
    );
    assert!(h.session.get_session(&pending).await.is_ok());
}

#[tokio::test]
async fn list_sessions_searches_tags_and_metadata_values() {
    let h = harness();
    let tagged = seed_session(&h, "tagged", "/p", 2, &[("msg-1", "one")]);
    let noted = seed_session(&h, "noted", "/p", 1, &[("msg-1", "two")]);
    seed_session(&h, "plain", "/p", 3, &[("msg-1", "three")]);
    h.meta.insert(&tagged, "tag", json!("Work"));
    h.meta.insert(&noted, "branch", json!("feature/NEEDLE-42"));
    // 非字符串的元数据值不参与匹配：`7` 只是数字元数据的值。
    h.meta.insert(&noted, "count", json!(7));
    assert_eq!(searched(&h, "work").await, ["tagged"]);
    assert_eq!(searched(&h, "needle").await, ["noted"]);
    assert_eq!(searched(&h, "ONE").await, ["tagged"]);
    assert!(searched(&h, "7").await.is_empty());
    // 响应带回 tag 与全部元数据（含非字符串值），标题取元数据或首条 prompt。
    let rows = h
        .session
        .list_sessions(ListSessionsParams::default())
        .await
        .unwrap();
    let [plain, tagged_row, noted_row] = &rows[..] else {
        panic!("three sessions are listed: {rows:?}")
    };
    assert_eq!(tagged_row.info.id, tagged);
    assert_eq!(tagged_row.tag.as_deref(), Some("Work"));
    assert_eq!(tagged_row.title.as_deref(), Some("one"));
    assert_eq!(
        tagged_row.metadata,
        Map::from_iter([
            ("first_prompt".to_owned(), json!("one")),
            ("tag".to_owned(), json!("Work")),
        ])
    );
    assert_eq!(
        noted_row.metadata,
        Map::from_iter([
            ("branch".to_owned(), json!("feature/NEEDLE-42")),
            ("count".to_owned(), json!(7)),
            ("first_prompt".to_owned(), json!("two")),
        ])
    );
    assert_eq!(plain.tag, None);
    assert_eq!(
        plain.metadata,
        Map::from_iter([("first_prompt".to_owned(), json!("three"))])
    );
    assert_eq!(plain.title.as_deref(), Some("three"));
}

#[tokio::test]
async fn list_sessions_bounds_are_inclusive() {
    let h = harness();
    seed_session(&h, "b", "/p", 100, &[("msg-1", "b")]);
    seed_session(&h, "c2", "/p", 150, &[("msg-1", "c2")]);
    seed_session(&h, "c1", "/p", 150, &[("msg-1", "c1")]);
    seed_session(&h, "d", "/p", 200, &[("msg-1", "d")]);
    seed_session(&h, "e", "/p", 250, &[("msg-1", "e")]);
    let window = |start: u64, end: u64| ListSessionsParams {
        start: Some(start),
        end: Some(end),
        ..Default::default()
    };
    // 闭区间：恰好等于 start 与 end 的会话都保留；`updated_at` 相同（c1、c2）时按会话 ID 升序。
    assert_eq!(listed(&h, window(150, 250)).await, ["e", "d", "c1", "c2"]);
    // 收窄 1 毫秒，两端恰好压线的那两个会话就被排除。
    assert_eq!(listed(&h, window(151, 249)).await, ["d"]);
}

#[tokio::test]
async fn get_session_reads_registered_sessions_from_the_registry() {
    let h = harness();
    let sid = h
        .session
        .create_session(CreateSessionParams {
            session_id: Some("s".into()),
            parent_session_id: Some("p".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    append(&h, &sid, "a").await;
    h.meta.insert(&sid, "first_prompt", json!("a"));
    h.session.change_cwd(&sid, PathBuf::from("/moved")).unwrap();
    let response = h.session.get_session(&sid).await.unwrap();
    // 目录、父会话与创建时刻取注册表：目录是变更后的工作目录，创建时刻是登记时刻。
    assert_eq!(response.info.id, sid);
    assert_eq!(response.info.directory, Path::new("/moved"));
    assert_eq!(
        response.info.parent_id.as_ref().map(|p| p.as_str()),
        Some("p")
    );
    assert_eq!(response.info.time.created, Some(1_735_670_000_000));
    assert_eq!(response.info.version.as_deref(), Some(APP_VERSION));
    assert_eq!(response.info.project_id, "default");
    assert_eq!(response.info.time.archived, None);
    // 标题回退到首条 prompt；大小与消息数仍来自转录摘要。
    assert_eq!(response.title.as_deref(), Some("a"));
    assert_eq!(response.message_count, Some(1));
    assert!(response.file_size.unwrap() > 0);
    assert!(response.tag.is_none());
    assert_eq!(response.metadata.get("first_prompt"), Some(&json!("a")));
    // 会话列表不经注册表：目录仍是 init 条目记录的创建目录。
    let listed = h
        .session
        .list_sessions(ListSessionsParams::default())
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].info.directory, std::env::current_dir().unwrap());
}

#[tokio::test]
async fn get_session_describes_foreign_sessions_without_an_init_entry() {
    let h = harness();
    let sid = SessionId::from("foreign");
    h.backend.seed(
        &sid,
        vec![serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/old","message":{"content":[{"type":"text","text":"hi"}]}})],
    );
    h.backend.touch(&sid, 5);
    h.meta.insert(&sid, "first_prompt", json!("hi"));
    let response = h.session.get_session(&sid).await.unwrap();
    // 既无登记也无 init：目录为空、版本取当前版本，其余来自转录摘要。
    assert_eq!(response.info.id, sid);
    assert!(response.info.directory.as_os_str().is_empty());
    assert_eq!(response.info.version.as_deref(), Some(APP_VERSION));
    assert!(response.info.parent_id.is_none());
    assert_eq!(response.title.as_deref(), Some("hi"));
    assert_eq!(response.message_count, Some(1));
    assert_eq!(response.info.time.updated, Some(5));
    assert_eq!(response.info.time.created, Some(0));
}

#[tokio::test]
async fn check_cross_project_resume_compares_the_original_directory_not_the_current_one() {
    let h = harness();
    let work = h._dir.path().join("work");
    let other = h._dir.path().join("other");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&other).unwrap();
    let sid = create_in(&h, Some("cp"), &work).await.context.session_id;
    // 工作目录变更后，会话仍在原项目里：判定比较的是原目录。
    h.session.change_cwd(&sid, other.clone()).unwrap();
    assert_eq!(
        h.session.check_cross_project_resume(&sid, &work).unwrap(),
        CrossProjectResumeResult::SameProject
    );
    // 原目录以去掉 Windows verbatim 前缀的普通写法返回。
    assert_eq!(
        h.session.check_cross_project_resume(&sid, &other).unwrap(),
        CrossProjectResumeResult::DifferentProject {
            directory: plain_canonical(&work),
            resume_command: format!(
                "cd {}\ncodeagent --sessions cp",
                plain_canonical(&work).display()
            )
        }
    );
}

#[tokio::test]
async fn export_session_keeps_an_explicit_txt_suffix_and_sanitizes_the_title() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let sid = create_in(&h, Some("export"), &work)
        .await
        .context
        .session_id;
    append(&h, &sid, "a").await;
    // 显式文件名已带 `.txt`：不再追加。
    let named = h
        .session
        .export_session(&sid, Some("notes.txt"))
        .await
        .unwrap();
    assert_eq!(named.filename, "notes.txt");
    assert_eq!(named.file_path, work.join("notes.txt"));
    assert!(named.file_path.is_file());
    // 标题里的路径分隔符与 Windows 禁用字符换成 `_`，首尾的 `_` 去掉，空格保留。
    h.meta
        .insert(&sid, "custom_title", json!("Fix: login/review?"));
    let titled = h.session.export_session(&sid, None).await.unwrap();
    assert_eq!(titled.filename, "Fix_ login_review.txt");
    assert_eq!(titled.file_path, work.join("Fix_ login_review.txt"));
    assert!(titled.file_path.is_file());
}

#[tokio::test]
async fn export_session_rejects_filenames_that_are_not_plain_file_names() {
    let h = harness();
    let work = h._dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let sid = create_in(&h, Some("export"), &work)
        .await
        .context
        .session_id;
    append(&h, &sid, "a").await;
    let escaped = h._dir.path().join("escape.txt"); // `work/../escape.txt`
    let absolute = work.join("abs.txt");
    let absolute_name = absolute.to_string_lossy().into_owned();
    // 不是纯文件名的显式文件名：上跳、绝对路径、带分隔符、`..`、空串。
    for filename in [
        "../escape.txt",
        absolute_name.as_str(),
        "sub/out.txt",
        "..",
        "",
    ] {
        assert!(
            matches!(
                h.session.export_session(&sid, Some(filename)).await,
                Err(SessionError::InvalidInput(_))
            ),
            "{filename:?}"
        );
    }
    // 没有任何文件被创建：会话目录仍是空的，上一级目录里也没有逃逸出来的文件。
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    assert!(!escaped.exists());
    assert!(!absolute.exists());
    // 校验先于一切查找与 I/O：会话未知时，非法文件名仍报 `InvalidInput` 而不是 `NotFound`。
    assert!(matches!(
        h.session
            .export_session(&"ghost".into(), Some("../escape.txt"))
            .await,
        Err(SessionError::InvalidInput(_))
    ));
    assert!(!escaped.exists());
    // 合法的纯文件名照常导出。
    assert_eq!(
        h.session
            .export_session(&sid, Some("out"))
            .await
            .unwrap()
            .filename,
        "out.txt"
    );
}

#[tokio::test]
async fn export_session_of_an_unregistered_session_uses_the_recorded_directory() {
    let h = harness();
    let recorded = h._dir.path().join("recorded");
    std::fs::create_dir(&recorded).unwrap();
    let recorded_cwd = recorded.to_string_lossy().into_owned();
    let sid = seed_session(&h, "seeded", &recorded_cwd, 1, &[("msg-1", "Export me")]);
    let result = h.session.export_session(&sid, None).await.unwrap();
    // 未登记的会话：输出目录取 init 条目记录的目录，标题回退到首条 prompt。
    assert_eq!(result.filename, "Export me.txt");
    assert_eq!(result.file_path, recorded.join("Export me.txt"));
    assert_eq!(result.message_count, 1);
    let text = std::fs::read_to_string(&result.file_path).unwrap();
    assert!(text.starts_with(&format!(
        "# codeagent session export\nsession: seeded\ncwd: {recorded_cwd}\n\n"
    )));
}

// ---- 代理式会话检索 ----

/// 候选会话日志条目：只填会话 ID 与标题——检索只经 ID 读取转录摘录与 tag，其余字段原样带回。
fn log_entry(sid: &SessionId, title: &str) -> SessionLogEntry {
    SessionLogEntry {
        session_id: sid.clone(),
        transcript_path: PathBuf::new(),
        cwd: None,
        title: Some(title.to_owned()),
        first_prompt: None,
        updated_at: None,
    }
}

/// 日志条目的会话 ID，按顺序。
fn log_ids(logs: &[SessionLogEntry]) -> Vec<&str> {
    logs.iter().map(|log| log.session_id.as_str()).collect()
}

/// 按给定下标顺序返回候选下标的排序器。
struct FakeRanker {
    order: Vec<usize>,
}

impl SearchRanker for FakeRanker {
    fn rank<'a>(
        &'a self,
        _query: &'a str,
        _candidates: &'a [SearchCandidate],
    ) -> BoxFuture<'a, Result<Vec<usize>, String>> {
        Box::pin(std::future::ready(Ok(self.order.clone())))
    }
}

/// 恒告失败的排序器。
struct FailingRanker;

impl SearchRanker for FailingRanker {
    fn rank<'a>(
        &'a self,
        _query: &'a str,
        _candidates: &'a [SearchCandidate],
    ) -> BoxFuture<'a, Result<Vec<usize>, String>> {
        Box::pin(std::future::ready(Err("boom".into())))
    }
}

/// `RecordingRanker` 记录的一条候选快照。
type SeenCandidate = (String, Option<String>, String);
/// `RecordingRanker` 每次调用收到的候选快照列表。
type SeenCandidates = Vec<SeenCandidate>;

/// 记下每次调用收到的候选 `(会话 ID, tag, 摘录)`，并按原序返回全部下标的排序器。
#[derive(Default)]
struct RecordingRanker {
    calls: Mutex<Vec<SeenCandidates>>,
}

impl SearchRanker for RecordingRanker {
    fn rank<'a>(
        &'a self,
        _query: &'a str,
        candidates: &'a [SearchCandidate],
    ) -> BoxFuture<'a, Result<Vec<usize>, String>> {
        self.calls.lock().unwrap().push(
            candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate.log.session_id.as_str().to_owned(),
                        candidate.tag.clone(),
                        candidate.excerpt.clone(),
                    )
                })
                .collect(),
        );
        Box::pin(std::future::ready(Ok((0..candidates.len()).collect())))
    }
}

/// `RecordingRanker` 记下的一个候选。
fn seen(id: &str, tag: Option<&str>, excerpt: &str) -> SeenCandidate {
    (id.to_owned(), tag.map(str::to_owned), excerpt.to_owned())
}

#[tokio::test]
async fn agentic_search_rejects_empty_input() {
    let h = harness();
    let logs = [log_entry(&SessionId::from("s"), "t")];
    // 空白检索词
    assert!(matches!(
        h.session.agentic_session_search("   ", &logs, None).await,
        Err(SessionError::InvalidInput(_))
    ));
    // 空候选
    assert!(matches!(
        h.session.agentic_session_search("q", &[], None).await,
        Err(SessionError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn agentic_search_without_a_ranker_fails_soft_to_an_empty_list() {
    let h = harness();
    let sid = seed_session(&h, "s", "/p", 1, &[("msg-1", "login flow")]);
    assert!(
        h.session
            .agentic_session_search("login", &[log_entry(&sid, "Fix login")], None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn agentic_search_applies_the_ranker_indices() {
    let h = harness();
    let s1 = seed_session(&h, "s1", "/p", 1, &[("msg-1", "one")]);
    let s2 = seed_session(&h, "s2", "/p", 2, &[("msg-1", "two")]);
    let s3 = seed_session(&h, "s3", "/p", 3, &[("msg-1", "three")]);
    let logs = vec![
        log_entry(&s1, "one"),
        log_entry(&s2, "two"),
        log_entry(&s3, "three"),
    ];
    let ranked = h.session.clone().with_ranker(Arc::new(FakeRanker {
        order: vec![2, 0, 99],
    }));
    let out = ranked
        .agentic_session_search("anything", &logs, None)
        .await
        .unwrap();
    // 越界下标 99 被忽略，有效下标按排序器给的顺序映射回日志条目。
    assert_eq!(
        out.iter()
            .map(|l| l.session_id.as_str())
            .collect::<Vec<_>>(),
        ["s3", "s1"]
    );
}

#[tokio::test]
async fn agentic_search_fails_soft_when_the_ranker_fails() {
    let h = harness();
    let s1 = seed_session(&h, "s1", "/p", 1, &[("msg-1", "one")]);
    let s2 = seed_session(&h, "s2", "/p", 2, &[("msg-1", "two")]);
    let s3 = seed_session(&h, "s3", "/p", 3, &[("msg-1", "three")]);
    let logs = vec![
        log_entry(&s1, "one"),
        log_entry(&s2, "two"),
        log_entry(&s3, "three"),
    ];
    let failing = h.session.clone().with_ranker(Arc::new(FailingRanker));
    assert!(
        failing
            .agentic_session_search("anything", &logs, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn agentic_search_ranker_is_shared_by_clones_and_the_first_one_wins() {
    let h = harness();
    let s1 = seed_session(&h, "s1", "/p", 1, &[("msg-1", "one")]);
    let s2 = seed_session(&h, "s2", "/p", 2, &[("msg-1", "two")]);
    let logs = vec![log_entry(&s1, "one"), log_entry(&s2, "two")];
    // 在克隆上注入：原句柄与其他克隆都能用；再次注入不生效（先注入者胜），也不 panic。
    let first = h
        .session
        .clone()
        .with_ranker(Arc::new(FakeRanker { order: vec![1, 0] }));
    let again = h.session.clone().with_ranker(Arc::new(FailingRanker));
    for session in [&h.session, &first, &again] {
        assert_eq!(
            log_ids(
                &session
                    .agentic_session_search("q", &logs, None)
                    .await
                    .unwrap()
            ),
            ["s2", "s1"]
        );
    }
}

#[tokio::test]
async fn agentic_search_hands_the_ranker_prefiltered_candidates_with_tag_and_excerpt() {
    let h = harness();
    let s1 = seed_session(&h, "s1", "/p", 1, &[("msg-1", "alpha"), ("msg-2", "beta")]);
    let s2 = seed_session(&h, "s2", "/p", 2, &[("msg-1", "gamma")]);
    let s3 = seed_session(&h, "s3", "/p", 3, &[("msg-1", "the LOGIN bug")]);
    h.meta.insert(&s2, "tag", json!("LOGIN"));
    // 不是字符串的 tag 视为没有。
    h.meta.insert(&s3, "tag", json!(7));
    let logs = vec![
        log_entry(&s1, "one"),
        log_entry(&s2, "two"),
        log_entry(&s3, "three"),
    ];
    let ranker = Arc::new(RecordingRanker::default());
    let session = h.session.clone().with_ranker(ranker.clone());
    // 检索词首尾的空白不参与匹配。
    let out = session
        .agentic_session_search(" login ", &logs, None)
        .await
        .unwrap();
    // 排序器收到：命中项在前（s2 经 tag、s3 经转录摘录），未命中项垫后；tag 与摘录已读好。
    let calls = ranker.calls.lock().unwrap();
    assert_eq!(
        calls.as_slice(),
        [vec![
            seen("s2", Some("LOGIN"), "gamma"),
            seen("s3", None, "the LOGIN bug"),
            seen("s1", None, "alpha\nbeta"),
        ]]
    );
    drop(calls);
    // 排序器返回原序下标：结果即预过滤顺序，日志条目的其余字段原样带回。
    assert_eq!(log_ids(&out), ["s2", "s3", "s1"]);
    assert_eq!(out[0].title.as_deref(), Some("two"));
}

#[tokio::test]
async fn agentic_search_hands_the_ranker_at_most_one_hundred_candidates() {
    let h = harness();
    // 120 个未命中候选在前，1 个命中候选在后：排序器只收到命中项与前 99 个未命中项。
    let mut logs: Vec<_> = (0..120)
        .map(|i| log_entry(&SessionId::from(format!("s{i}")), "filler"))
        .collect();
    logs.push(log_entry(&SessionId::from("hit"), "Find me"));
    let ranker = Arc::new(RecordingRanker::default());
    let session = h.session.clone().with_ranker(ranker.clone());
    let out = session
        .agentic_session_search("find", &logs, None)
        .await
        .unwrap();
    let calls = ranker.calls.lock().unwrap();
    let [candidates] = calls.as_slice() else {
        panic!("the ranker is called exactly once: {calls:?}")
    };
    assert_eq!(candidates.len(), 100);
    assert_eq!(candidates[0], seen("hit", None, ""));
    assert_eq!(candidates[1], seen("s0", None, ""));
    assert_eq!(candidates[99], seen("s98", None, ""));
    drop(calls);
    assert_eq!(log_ids(&out)[0], "hit");
    assert_eq!(log_ids(&out)[1], "s0");
    assert_eq!(log_ids(&out)[99], "s98");
}

#[tokio::test]
async fn agentic_search_treats_an_unreadable_transcript_as_an_empty_excerpt() {
    let h = harness();
    let s1 = seed_session(&h, "s1", "/p", 1, &[("msg-1", "readable")]);
    // 没有转录的会话：读取失败，摘录为空，不影响其余候选。
    let ghost = SessionId::from("ghost");
    let logs = vec![log_entry(&ghost, "ghost"), log_entry(&s1, "one")];
    let ranker = Arc::new(RecordingRanker::default());
    let session = h.session.clone().with_ranker(ranker.clone());
    let out = session
        .agentic_session_search("anything", &logs, None)
        .await
        .unwrap();
    let calls = ranker.calls.lock().unwrap();
    assert_eq!(
        calls.as_slice(),
        [vec![seen("ghost", None, ""), seen("s1", None, "readable")]]
    );
    drop(calls);
    assert_eq!(log_ids(&out), ["ghost", "s1"]);
}

#[tokio::test]
async fn agentic_search_returns_nothing_once_cancelled() {
    let h = harness();
    let sid = seed_session(&h, "s", "/p", 1, &[("msg-1", "login flow")]);
    let logs = vec![log_entry(&sid, "Fix login")];
    let ranker = Arc::new(RecordingRanker::default());
    let session = h.session.clone().with_ranker(ranker.clone());
    let signal = CancellationToken::new();
    signal.cancel();
    // 已取消：空结果，且不再调用排序器。
    assert!(
        session
            .agentic_session_search("login", &logs, Some(signal))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(ranker.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn agentic_search_returns_nothing_when_every_index_is_out_of_range() {
    let h = harness();
    let s1 = seed_session(&h, "s1", "/p", 1, &[("msg-1", "one")]);
    let logs = vec![log_entry(&s1, "one")];
    let session = h
        .session
        .clone()
        .with_ranker(Arc::new(FakeRanker { order: vec![1, 2] }));
    assert!(
        session
            .agentic_session_search("anything", &logs, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn agentic_search_with_the_no_ranker_fails_soft_to_an_empty_list() {
    let h = harness();
    let sid = seed_session(&h, "s", "/p", 1, &[("msg-1", "login flow")]);
    let session = h.session.clone().with_ranker(Arc::new(NoRanker));
    assert!(
        session
            .agentic_session_search("login", &[log_entry(&sid, "Fix login")], None)
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- 恢复的创建时间 ----

/// 恢复会话不得把恢复时刻当成创建时刻：created 仍等于首次创建时间，updated 继续按摘要逻辑。
#[tokio::test]
async fn restoring_a_session_keeps_the_original_creation_time() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    let before = h.session.get_session(&sid).await.unwrap().info.time;
    assert_eq!(before.created, Some(1_735_670_000_000));
    assert!(h.session.close_session(&sid, None).await.unwrap().disposed);
    // 时钟在关闭之后已经推进；恢复如果读当前时钟，created 会变成新值。
    h.session.open_session(&sid, None, None).await.unwrap();
    let after = h.session.get_session(&sid).await.unwrap().info.time;
    assert_eq!(
        after.created, before.created,
        "created 取转录记录的原始时间"
    );
    assert_eq!(after.updated, before.updated, "updated 仍按转录摘要计算");
}

/// 旧转录没有可靠时间：created 记为未知（0），而不是用恢复时刻伪造一个创建时间。
#[tokio::test]
async fn restoring_a_legacy_transcript_reports_an_unknown_creation_time() {
    let h = harness();
    let sid = SessionId::from("legacy");
    h.backend.seed(
        &sid,
        vec![
            json!({"type":"user","uuid":"u1","message":{"content":[{"type":"text","text":"hi"}]}}),
        ],
    );
    // 摘要的修改时间被推进过，但它不是创建时间；条目本身没有 timestamp 字段。
    h.backend.touch(&sid, 42);
    h.session.open_session(&sid, None, None).await.unwrap();
    let info = h.session.get_session(&sid).await.unwrap().info;
    assert_eq!(info.time.created, Some(0), "未知创建时间不得用恢复时刻顶替");
    assert_eq!(info.time.updated, Some(42));
}

// ---- 消息事件：message/created 与 message/removed ----

/// 记录下来的 `session-management/message/created` 事件：消息 ID 与事件里的 uuid，按发布顺序。
fn created_events(h: &Harness) -> Vec<(String, String)> {
    h.sink
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            RecordedEvent::MessageCreated(_, p) => Some((p.message_id.0.clone(), p.uuid.clone())),
            _ => None,
        })
        .collect()
}

/// 记录下来的 `session-management/message/removed` 事件：消息 ID 与被移除消息的 uuid，按发布顺序。
fn removed_events(h: &Harness) -> Vec<(String, Option<String>)> {
    h.sink
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            RecordedEvent::MessageRemoved(_, p) => Some((
                p.message_id.0.clone(),
                p.info.as_ref().map(|info| info.uuid.clone()),
            )),
            _ => None,
        })
        .collect()
}

/// 当前消息视图里各消息的 uuid，按视图顺序。
fn view_uuids(h: &Harness, sid: &SessionId) -> Vec<String> {
    h.session
        .get_session_messages(sid, None)
        .unwrap()
        .messages
        .into_iter()
        .map(|message| message.head().uuid.clone())
        .collect()
}

#[tokio::test]
async fn append_publishes_one_created_event_per_message() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "m1").await;
    append(&h, &sid, "m2").await;
    let created = created_events(&h);
    let ids: Vec<&str> = created.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["m1", "m2"]);
    // 事件里的 uuid 就是进入消息视图的消息 uuid。
    let uuids = view_uuids(&h, &sid);
    assert_eq!(created[0].1, uuids[0]);
    assert_eq!(created[1].1, uuids[1]);
    assert!(
        h.sink
            .events
            .lock()
            .unwrap()
            .iter()
            .all(|event| match event {
                RecordedEvent::MessageCreated(session_id, _p) => *session_id == sid,
                _ => true,
            })
    );
    assert!(removed_events(&h).is_empty());
}

/// 消息里唯一文本块的内容；不是单文本块时 panic。
fn text_of(message: &Message) -> &str {
    match message.blocks() {
        [MessageBlock::Text { text }] => text,
        other => panic!("expected one text block, got {other:?}"),
    }
}

#[tokio::test]
async fn message_events_carry_the_message_itself() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "m1").await;
    let created = h
        .sink
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            RecordedEvent::MessageCreated(_, payload) => Some(payload.clone()),
            _ => None,
        })
        .expect("append publishes message/created");
    let stored = h
        .session
        .get_session_messages(&sid, None)
        .unwrap()
        .messages
        .remove(0);
    // 事件自带进入视图的那条消息：标识与内容都和会话里的一致。
    assert_eq!(created.message_id, created.message.head().id);
    assert_eq!(created.uuid, created.message.head().uuid);
    assert_eq!(created.message.head().id.0, "m1");
    assert_eq!(text_of(&created.message), "m1");
    assert_eq!(created.message.head().uuid, stored.head().uuid);
    assert_eq!(text_of(&created.message), text_of(&stored));

    h.session
        .delete_message(
            &sid,
            MessageRange {
                start: MessageId("m1".into()),
                end: MessageId("m1".into()),
            },
            None,
        )
        .await
        .unwrap();
    let removed = h
        .sink
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            RecordedEvent::MessageRemoved(_, payload) => Some(payload.info.clone()),
            _ => None,
        })
        .expect("delete publishes message/removed")
        .expect("the session plugin knows the removed message");
    assert_eq!(removed.message.head().id.0, "m1");
    assert_eq!(removed.uuid, stored.head().uuid);
    assert_eq!(text_of(&removed.message), text_of(&stored));
}

#[tokio::test]
async fn insert_and_replace_do_not_publish_message_events() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "m1").await;
    append(&h, &sid, "m2").await;
    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: MessageId("m2".into()),
                end: MessageId("m2".into()),
            },
            vec![user_message("m3", "three")],
            None,
        )
        .await
        .unwrap();
    // 插到末尾、插到锚点之前都不算追加。
    h.session
        .insert_message(&sid, None, vec![user_message("m4", "four")], None)
        .await
        .unwrap();
    h.session
        .insert_message(
            &sid,
            Some(MessageId("m1".into())),
            vec![user_message("m0", "zero")],
            None,
        )
        .await
        .unwrap();
    assert_eq!(created_events(&h).len(), 2);
    assert!(removed_events(&h).is_empty());
}

#[tokio::test]
async fn delete_publishes_one_removed_event_per_message() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "m1").await;
    append(&h, &sid, "m2").await;
    append(&h, &sid, "m3").await;
    let uuids = view_uuids(&h, &sid);
    h.session
        .delete_message(
            &sid,
            MessageRange {
                start: MessageId("m1".into()),
                end: MessageId("m2".into()),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        removed_events(&h),
        [
            ("m1".to_owned(), Some(uuids[0].clone())),
            ("m2".to_owned(), Some(uuids[1].clone())),
        ]
    );
    // 删除不产生 created。
    assert_eq!(created_events(&h).len(), 3);
    assert!(
        h.sink
            .events
            .lock()
            .unwrap()
            .iter()
            .all(|event| match event {
                RecordedEvent::MessageRemoved(session_id, _p) => *session_id == sid,
                _ => true,
            })
    );
}

#[tokio::test]
async fn rewind_publishes_one_removed_event_per_removed_message() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "m1").await;
    append(&h, &sid, "m2").await;
    append(&h, &sid, "m3").await;
    let uuids = view_uuids(&h, &sid);
    h.session
        .rewind_message(&sid, MessageId("m2".into()), None)
        .await
        .unwrap();
    // 锚点消息及其后的消息各发布一次，按视图顺序。
    assert_eq!(
        removed_events(&h),
        [
            ("m2".to_owned(), Some(uuids[1].clone())),
            ("m3".to_owned(), Some(uuids[2].clone())),
        ]
    );
}

#[tokio::test]
async fn failed_writes_publish_no_message_events() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "m1").await;
    let before = h.sink.events.lock().unwrap().len();
    assert!(
        h.session
            .append_message(
                &sid,
                user_message("m2", "two"),
                Some(MessageRevision {
                    revision_id: "stale".into(),
                }),
            )
            .await
            .is_err()
    );
    assert!(
        h.session
            .delete_message(
                &sid,
                MessageRange {
                    start: MessageId("missing".into()),
                    end: MessageId("missing".into()),
                },
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(h.sink.events.lock().unwrap().len(), before);
}

/// 持久化中途失败：回退边界已落盘、重写的后缀失败。写入以错误结束，内存视图对齐磁盘，
/// 但这次写入没有成功，不发布任何消息事件。
#[tokio::test]
async fn failed_edit_publishes_no_message_events() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c", "d"] {
        append(&h, &sid, id).await;
    }
    let before = h.sink.events.lock().unwrap().len();
    h.backend.fail_append(true);
    assert!(matches!(
        h.session
            .delete_message(
                &sid,
                MessageRange {
                    start: MessageId("b".into()),
                    end: MessageId("c".into()),
                },
                None,
            )
            .await,
        Err(DeleteMessageError::Write(MessageWriteError::Transcript(_)))
    ));
    // 唯一的 op 条目没有落盘：视图与文件都不变，也没有任何消息事件。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b", "c", "d"]);
    assert_eq!(view.revision, revision_id(4));
    assert_eq!(h.backend.entries(&sid).len(), 5);
    assert_eq!(h.sink.events.lock().unwrap().len(), before);
}

#[tokio::test]
async fn a_non_persistent_message_stays_out_of_the_transcript() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    let mut transient = user_message("b", "ephemeral");
    transient.head_mut().is_persist = false;
    h.session
        .append_message(&sid, transient, None)
        .await
        .unwrap();
    // 内存视图里两条都在，修订照常推进。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b"]);
    // 转录里只有 a：init 与 a 两条。
    let entries = h.backend.entries(&sid);
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|entry| !entry.to_string().contains("ephemeral"))
    );
    // 重新打开后，不持久化的消息不再出现。
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a"]);
}

/// 追加一条 `is_persist` 可指定的 user 消息，返回回执。
async fn append_with_persist(
    h: &Harness,
    sid: &SessionId,
    id: &str,
    is_persist: bool,
) -> AppendReceipt {
    let mut message = user_message(id, id);
    message.head_mut().is_persist = is_persist;
    h.session.append_message(sid, message, None).await.unwrap()
}

#[tokio::test]
async fn delete_persists_only_the_range_between_persistent_messages() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    append_with_persist(&h, &sid, "b", false).await;
    append(&h, &sid, "c").await;
    h.session
        .delete_message(
            &sid,
            MessageRange {
                start: MessageId("a".into()),
                end: MessageId("c".into()),
            },
            None,
        )
        .await
        .unwrap();
    // 内存里三条都被删掉。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert!(ids_of(&view).is_empty());
    // 落盘的操作条目只覆盖持久化的 a 与 c：b 不在转录里。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 4); // init, a, c, op
    assert_eq!(disk[3]["type"], "operation");
    assert_eq!(disk[3]["subtype"], "delete");
    assert_eq!(disk[3]["from"], disk[1]["uuid"]);
    assert_eq!(disk[3]["to"], disk[2]["uuid"]);
    // 重开后按持久化区间重放，视图同样为空。
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert!(ids_of(&view).is_empty());
}

#[tokio::test]
async fn replace_narrows_its_persisted_range_to_persistent_messages() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append_with_persist(&h, &sid, "a", false).await;
    append(&h, &sid, "b").await;
    append(&h, &sid, "c").await;
    append_with_persist(&h, &sid, "d", false).await;
    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: MessageId("a".into()),
                end: MessageId("d".into()),
            },
            vec![user_message("x", "x")],
            None,
        )
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["x"]);
    // 替换区间收拢到 b 与 c；a、d 不持久化，不在转录里。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 4); // init, b, c, op
    assert_eq!(disk[3]["subtype"], "replace");
    assert_eq!(disk[3]["from"], disk[1]["uuid"]);
    assert_eq!(disk[3]["to"], disk[2]["uuid"]);
    assert_eq!(disk[3]["with"].as_array().unwrap().len(), 1);
    // 重开后同一份视图：b、c 被替换成 x。
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["x"]);
}

#[tokio::test]
async fn replace_without_a_persisted_range_still_persists_its_new_messages() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append_with_persist(&h, &sid, "a", false).await;
    append_with_persist(&h, &sid, "b", false).await;
    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: MessageId("a".into()),
                end: MessageId("b".into()),
            },
            vec![user_message("x", "x")],
            None,
        )
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["x"]);
    // 区间内没有持久化消息，新消息以 `insert` 落盘。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 2); // init, op
    assert_eq!(disk[1]["subtype"], "insert");
    assert!(disk[1].get("from").is_none());
    assert_eq!(disk[1]["with"].as_array().unwrap().len(), 1);
    // 重开后视图仍是 x。
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["x"]);
}

#[tokio::test]
async fn operations_over_only_non_persistent_messages_are_not_persisted() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append_with_persist(&h, &sid, "a", false).await;
    h.session
        .delete_message(&sid, single("a"), None)
        .await
        .unwrap();
    // 内存视图已清空，但没有任何持久化内容需要落盘。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert!(ids_of(&view).is_empty());
    // 一条持久化条目都没有：会话仍停在「待落盘」，磁盘上没有转录文件。
    assert!(h.backend.entries(&sid).is_empty());
    assert!(h.backend.created().is_empty());
    // 空会话关闭后不复存在（磁盘上没有可恢复的内容）。
    h.session.close_session(&sid, None).await.unwrap();
    assert!(matches!(
        h.session.open_session(&sid, None, None).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn rewind_persists_the_nearest_persistent_anchor() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    append_with_persist(&h, &sid, "b", false).await;
    append(&h, &sid, "c").await;
    // 回退到 b：内存里移除 b、c，保留 a。
    h.session
        .rewind_message(&sid, MessageId("b".into()), None)
        .await
        .unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a"]);
    // 落盘锚点取 b 之后最近的一条持久化消息 c。
    let disk = h.backend.entries(&sid);
    assert_eq!(disk.len(), 4); // init, a, c, op
    assert_eq!(disk[3]["type"], "operation");
    assert_eq!(disk[3]["subtype"], "rewind");
    assert_eq!(disk[3]["anchor"], disk[2]["uuid"]);
    // 重开后视图仍是 a。
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a"]);
}

#[tokio::test]
async fn a_muted_message_does_not_emit_message_created() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    let mut muted = user_message("b", "quiet");
    muted.head_mut().is_mute = true;
    h.session.append_message(&sid, muted, None).await.unwrap();
    // 静音消息仍进入视图，只是没有 `session-management/message/created`。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b"]);
    let events = h.sink.events.lock().unwrap();
    let announced: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            RecordedEvent::MessageCreated(_, payload) => Some(payload.message_id.0.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(announced, ["a"]);
}

#[tokio::test]
async fn removing_a_muted_message_does_not_emit_message_removed() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    let mut muted = user_message("b", "quiet");
    muted.head_mut().is_mute = true;
    h.session.append_message(&sid, muted, None).await.unwrap();
    h.session
        .delete_message(&sid, single("b"), None)
        .await
        .unwrap();
    let events = h.sink.events.lock().unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RecordedEvent::MessageRemoved(..)))
    );
}

#[tokio::test]
async fn a_muted_message_keeps_its_marker_after_the_transcript_reloads() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    let mut muted = user_message("b", "quiet");
    muted.head_mut().is_mute = true;
    h.session.append_message(&sid, muted, None).await.unwrap();
    // 静音标记随条目落盘：关闭后从转录恢复，仍然静音而不是变回普通消息。
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b"]);
    assert!(!view.messages[0].head().is_mute, "普通消息不得被误标为静音");
    assert!(view.messages[1].head().is_mute, "静音标记必须随转录恢复");
}

#[tokio::test]
async fn a_muted_message_inserted_by_an_edit_keeps_its_marker_after_reload() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    let mut muted = user_message("b", "quiet");
    muted.head_mut().is_mute = true;
    // 编辑类写入把新消息内联在 op 条目里，落盘形态必须与追加一致。
    h.session
        .insert_message(&sid, None, vec![muted], None)
        .await
        .unwrap();
    h.session.close_session(&sid, None).await.unwrap();
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b"]);
    assert!(
        view.messages[1].head().is_mute,
        "op 内联条目也要带上静音标记"
    );
}

#[tokio::test]
async fn edits_skipping_non_persistent_messages_do_not_write() {
    let h = harness();
    let created = create(&h, Some("s")).await;
    let sid = created.context.session_id;
    append(&h, &sid, "a").await;
    let mut transient = user_message("b", "ephemeral");
    transient.head_mut().is_persist = false;
    h.session
        .append_message(&sid, transient, None)
        .await
        .unwrap();
    h.session
        .delete_message(&sid, single("b"), None)
        .await
        .unwrap();
    // 区间里没有持久化条目：内存视图照常变化，盘上不写 op。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a"]);
    assert_eq!(view.revision, revision_id(3));
    assert_eq!(h.backend.entries(&sid).len(), 2); // init, a
}

// ---- 子代理会话查询（父子关系由落点给出） ----

/// 以读取形态种下一个挂在 `parent` 下的子代理会话：后端登记父子关系（模拟转录落在父会话目录的
/// `subagents/` 下）。
fn seed_sub_session(
    h: &Harness,
    id: &str,
    cwd: &str,
    parent: &SessionId,
    updated_at: u64,
) -> SessionId {
    let sid = SessionId::from(id);
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, cwd, PermissionMode::Default, Some(parent)),
            envelope_entry(&sid, "msg-1", "child"),
        ],
    );
    h.backend.touch(&sid, updated_at);
    h.backend.set_parent(&sid, parent);
    h.meta.insert(&sid, "first_prompt", json!("child"));
    sid
}

#[tokio::test]
async fn get_sub_session_reads_the_child_under_its_parent() {
    let h = harness();
    let parent = seed_session(&h, "parent", "/proj", 300, &[("msg-1", "p")]);
    let child = seed_sub_session(&h, "child", "/proj", &parent, 200);

    let response = h.session.get_sub_session(&child, &parent).await.unwrap();
    assert_eq!(response.info.id, child);
    assert_eq!(response.info.parent_id.as_ref(), Some(&parent));
    assert_eq!(response.info.parent_type, Some(ParentType::Parent));
    // 子代理会话的转录不在主扫描里，大小与消息数仍取自它自己的文件（init 是旁路元数据，不计消息）。
    assert_eq!(response.message_count, Some(1));
    assert!(response.file_size.is_some());
}

#[tokio::test]
async fn get_sub_session_rejects_another_parent_and_unknown_children() {
    let h = harness();
    let parent = seed_session(&h, "parent", "/proj", 300, &[("msg-1", "p")]);
    let other = seed_session(&h, "other", "/proj", 100, &[("msg-1", "o")]);
    let child = seed_sub_session(&h, "child", "/proj", &parent, 200);

    assert!(matches!(
        h.session.get_sub_session(&child, &other).await,
        Err(SessionError::NotFound)
    ));
    assert!(matches!(
        h.session
            .get_sub_session(&SessionId::from("ghost"), &parent)
            .await,
        Err(SessionError::NotFound)
    ));
    // 不带父会话提示时仍按会话 ID 读到（既有行为不变），并且能识别出它是子代理会话。
    let plain = h.session.get_session(&child).await.unwrap();
    assert_eq!(plain.info.parent_type, Some(ParentType::Parent));
}

#[tokio::test]
async fn list_sessions_lists_sub_sessions_only_when_requested() {
    let h = harness();
    let parent = seed_session(&h, "parent", "/proj", 300, &[("msg-1", "p")]);
    let child = seed_sub_session(&h, "child", "/proj", &parent, 200);

    // 缺省：与变更前一致，只有主转录。
    assert_eq!(listed(&h, ListSessionsParams::default()).await, ["parent"]);

    // 打开开关：父会话与子代理会话一起按更新时间倒序，子会话带父会话与形态。
    let responses = h
        .session
        .list_sessions(ListSessionsParams {
            with_sub_session: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed_ids(&responses), ["parent", "child"]);
    let child_response = responses
        .iter()
        .find(|response| response.info.id == child)
        .unwrap();
    assert_eq!(child_response.info.parent_id.as_ref(), Some(&parent));
    assert_eq!(child_response.info.parent_type, Some(ParentType::Parent));
    assert_eq!(child_response.message_count, Some(1));
    // 根会话没有形态可断言：省略而不是猜 root / fork_root。
    let parent_response = responses
        .iter()
        .find(|response| response.info.id == parent)
        .unwrap();
    assert_eq!(parent_response.info.parent_type, None);

    // 过滤条件同样作用于子代理会话。
    assert_eq!(
        listed(
            &h,
            ListSessionsParams {
                with_sub_session: Some(true),
                search: Some("nomatch".to_owned()),
                ..Default::default()
            }
        )
        .await,
        Vec::<String>::new()
    );
}

/// 父会话断言命中：`open_session(child, Some(parent))` 恢复出消息与父子关系。
#[tokio::test]
async fn open_session_with_the_parent_assertion_opens_the_child_under_its_parent() {
    let h = harness();
    let parent = seed_session(&h, "parent", "/proj", 300, &[("msg-1", "p")]);
    let child = seed_sub_session(&h, "child", "/proj", &parent, 200);

    let handle = h
        .session
        .open_session(&child, None, Some(&parent))
        .await
        .unwrap();
    assert_eq!(handle.context.parent_session_id.as_ref(), Some(&parent));
    // 恢复通知把父子关系一并带出：订阅方（例如元数据与公共事件投影）不必再回读转录。
    let restored = h
        .sink
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            RecordedEvent::StateRestored(event_session, payload) if *event_session == child => {
                Some((payload.parent_session_id.clone(), payload.parent_type))
            }
            _ => None,
        });
    assert_eq!(
        restored,
        Some((Some(parent.clone()), Some(ParentType::Parent))),
        "按父会话断言打开时 state-restored 带父会话与形态"
    );
    assert_eq!(
        ids_of(&h.session.get_session_messages(&child, None).unwrap()),
        ["msg-1"]
    );
}

/// 父会话对不上：路径证明这条会话不挂在断言给出的父会话下，按不存在处理。
#[tokio::test]
async fn open_session_with_a_mismatched_parent_assertion_is_not_found() {
    let h = harness();
    let parent = seed_session(&h, "parent", "/proj", 300, &[("msg-1", "p")]);
    let other = seed_session(&h, "other", "/proj", 100, &[("msg-1", "o")]);
    let child = seed_sub_session(&h, "child", "/proj", &parent, 200);

    assert!(matches!(
        h.session.open_session(&child, None, Some(&other)).await,
        Err(SessionError::NotFound)
    ));
}

/// 不给断言时保持既有行为：按会话 ID 的两级定位仍能恢复子代理会话。
#[tokio::test]
async fn open_session_without_the_parent_assertion_still_locates_the_child() {
    let h = harness();
    let parent = seed_session(&h, "parent", "/proj", 300, &[("msg-1", "p")]);
    let child = seed_sub_session(&h, "child", "/proj", &parent, 200);

    let handle = h.session.open_session(&child, None, None).await.unwrap();
    assert_eq!(handle.context.parent_session_id.as_ref(), Some(&parent));
    assert_eq!(
        ids_of(&h.session.get_session_messages(&child, None).unwrap()),
        ["msg-1"]
    );
}

/// 用同一份内存转录后端重建一个 `Session`：`open_session` 会重放转录条目。
fn reopen(h: &Harness) -> Session {
    let (transcript, pending) = transcript_service_with_pending(&h.backend);
    Session::new(
        transcript,
        meta_service().0,
        Arc::new(h.sink.clone()),
        test_config(h._dir.path()),
        pending,
    )
    .with_clock(counting_clock())
    .with_random(counting_random())
}

/// 视图投影（替换后的消息全部非持久化）只改内存视图：不写操作条目，重放后得到原文。
///
/// 否则重放会把被替换的区间从可见历史里删掉——这正是 history-prune 需要的语义。
#[tokio::test]
async fn replace_with_view_only_messages_writes_no_op_and_replays_originals() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c"] {
        append(&h, &sid, id).await;
    }
    let original = h.session.get_session_messages(&sid, None).unwrap();
    let b_id = MessageId("b".into());
    let mut copy = original.messages[1].clone();
    copy.head_mut().is_persist = false;
    copy.head_mut().is_mute = true;

    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: b_id.clone(),
                end: b_id,
            },
            vec![copy],
            None,
        )
        .await
        .unwrap();

    // 内存视图：b 被换成非持久化副本，其余消息不动。
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "b", "c"]);
    assert!(!view.messages[1].head().is_persist);
    assert!(view.messages[1].head().is_mute);

    // 转录里没有操作条目：视图投影不落盘。
    let disk = h.backend.entries(&sid);
    assert!(
        disk.iter()
            .all(|entry| entry.get("subtype").and_then(Value::as_str) != Some("replace")),
        "视图投影不能写操作条目"
    );

    // 重启（重放转录）后得到原文，投影副本不落盘。
    let restored = reopen(&h);
    restored.open_session(&sid, None, None).await.unwrap();
    let replayed = restored.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&replayed), ["a", "b", "c"]);
    assert!(replayed.messages[1].head().is_persist);
    let text_of = |message: &Message| {
        message
            .conversation()
            .unwrap()
            .content
            .iter()
            .find_map(|block| match block {
                MessageBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .expect("text block")
    };
    assert_eq!(
        text_of(&replayed.messages[1]),
        text_of(&original.messages[1])
    );
}

/// 视图投影副本带着原条目 uuid：删除它必须真正删掉持久化原文，而不是跳过后留下可重放的原文。
#[tokio::test]
async fn deleting_a_view_projection_copy_removes_the_persisted_original() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    for id in ["a", "b", "c"] {
        append(&h, &sid, id).await;
    }
    let original = h.session.get_session_messages(&sid, None).unwrap();
    let b_id = MessageId("b".into());
    let mut copy = original.messages[1].clone();
    {
        let head = copy.head_mut();
        let original_uuid = head.uuid.clone();
        head.is_persist = false;
        head.is_mute = true;
        head.meta.insert(
            context_management_contracts::ORIGINAL_UUID_META.to_owned(),
            Value::String(original_uuid),
        );
    }
    h.session
        .replace_message(
            &sid,
            MessageRange {
                start: b_id.clone(),
                end: b_id.clone(),
            },
            vec![copy],
            None,
        )
        .await
        .unwrap();

    // 删除投影副本：锚点经副本元数据还原成原条目，持久化历史真的少了 b。
    h.session
        .delete_message(
            &sid,
            MessageRange {
                start: b_id,
                end: MessageId("b".into()),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&h.session.get_session_messages(&sid, None).unwrap()),
        ["a", "c"]
    );
    let restored = reopen(&h);
    restored.open_session(&sid, None, None).await.unwrap();
    assert_eq!(
        ids_of(&restored.get_session_messages(&sid, None).unwrap()),
        ["a", "c"],
        "重放转录后原文也不能回来"
    );
}

/// 关闭/删除会话时必须回收该会话的 swap 实例目录；重新打开后会创建新的实例目录。
#[tokio::test]
async fn close_and_delete_cleanup_session_swap_instances() {
    let h = harness();
    let sid = create(&h, Some("s")).await.context.session_id;
    append(&h, &sid, "a").await;
    let swap_base = h._dir.path().join("swap").join(sid.as_str());
    assert!(swap_base.exists(), "open/create 应为会话建立 swap 实例目录");

    h.session.close_session(&sid, None).await.unwrap();
    assert!(!swap_base.exists(), "关闭会话后不应残留 swap 实例目录");

    h.session.open_session(&sid, None, None).await.unwrap();
    assert!(swap_base.exists(), "重新打开应创建新的 swap 实例目录");
    h.session.delete_session(&sid).await.unwrap();
    assert!(!swap_base.exists(), "删除会话后不应残留 swap 实例目录");
}

/// 异常 op 条目：非法内联条目丢弃，重复 uuid 的 insert 整体忽略，视图保持与旧 replay 一致。
#[tokio::test]
async fn restore_op_drops_malformed_inline_entries_and_rejects_duplicate_insert() {
    let h = harness();
    let sid = SessionId::from("op-edge");
    let bad_missing_uuid = serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": "missing uuid"}
    });
    let bad_type = serde_json::json!({
        "type": "bogus",
        "uuid": "bogus-uuid",
        "message": {"role": "user", "content": "bad type"}
    });
    let replace = serde_json::json!({
        "type": "operation",
        "subtype": "replace",
        "from": "b-uuid",
        "to": "b-uuid",
        "with": [bad_missing_uuid, bad_type]
    });
    let duplicate_insert = serde_json::json!({
        "type": "operation",
        "subtype": "insert",
        "anchor": "a-uuid",
        "with": [envelope_entry(&sid, "a", "dup")]
    });
    h.backend.seed(
        &sid,
        vec![
            init_on_disk(&sid, "/proj", PermissionMode::Default, None),
            envelope_entry(&sid, "a", "a"),
            envelope_entry(&sid, "b", "b"),
            envelope_entry(&sid, "c", "c"),
            replace,
            duplicate_insert,
        ],
    );
    h.session.open_session(&sid, None, None).await.unwrap();
    let view = h.session.get_session_messages(&sid, None).unwrap();
    assert_eq!(ids_of(&view), ["a", "c"]);
}
