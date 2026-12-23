use context_management_contracts::transcript::{UserEntryInputExt, UserMessageExt};
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use context_management_contracts::BoxFuture;
use context_management_contracts::session::{ListSessionsParams, MessageBlock, MessageId};
use context_management_contracts::transcript::chunked_entries_stream;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, ChainEntryInput, DeleteReport, EntryInput, EntryRecord,
    EntryValue, OperationId, ReadChunk, ReadDirection, ReadParams, ReadStreamParams, RevertAnchor,
    RevertBoundaryInput, Revision, SessionInitEntryInput, StoreError, TranscriptApi,
    TranscriptError, TranscriptMessageInput, TranscriptStoreBackend, TranscriptSummary,
    TranscriptTarget, UserEntryInput, UserMessage,
};
use core_contracts::SessionId;

#[test]
fn rejects_a_second_backend_of_the_same_kind() {
    // 没有配置指纹的后端（默认 `None`）：同类重复注册一律冲突，先注册者生效。
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();

    assert!(matches!(
        transcript.register_store(Box::new(TestBackend::new("jsonl"))),
        Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == "jsonl"
    ));
}

/// R35：同类后端以**相同**配置指纹重复注册是幂等的——`Ok(())`，先注册的实例保留，注册表不膨胀。
#[test]
fn re_registering_the_same_kind_with_an_identical_config_fingerprint_is_idempotent() {
    let transcript = Transcript::new();
    let first = TestBackend::with_fingerprint("jsonl", Some("config-a"));
    let first_created = Arc::clone(&first.created_sessions);
    transcript.register_store(Box::new(first)).unwrap();
    let second = TestBackend::with_fingerprint("jsonl", Some("config-a"));
    let second_created = Arc::clone(&second.created_sessions);
    transcript.register_store(Box::new(second)).unwrap();

    // 注册表里仍只有一个 jsonl 候选：list 对全部候选取并集，占位摘要每个后端一份。
    assert_eq!(
        resolve(transcript.list_transcripts(&ListSessionsParams::default()))
            .unwrap()
            .len(),
        1
    );
    // 先注册者保留：会话选型到第一个实例，第二个实例从未被调用。
    let session = SessionId::from("session");
    resolve(transcript.create_transcripts(&session, Path::new("/project"), None)).unwrap();
    assert_eq!(
        first_created.lock().unwrap().as_slice(),
        std::slice::from_ref(&session)
    );
    assert!(second_created.lock().unwrap().is_empty());
}

/// R35：指纹不同，或任一方没有指纹（`None`），同类重复注册都是冲突。
#[test]
fn different_or_missing_config_fingerprints_conflict_for_the_same_kind() {
    // 不同指纹。
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::with_fingerprint(
            "jsonl",
            Some("config-a"),
        )))
        .unwrap();
    assert!(matches!(
        transcript.register_store(Box::new(TestBackend::with_fingerprint(
            "jsonl",
            Some("config-b")
        ))),
        Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == "jsonl"
    ));

    // 先注册者有指纹、后来者没有。
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::with_fingerprint(
            "jsonl",
            Some("config-a"),
        )))
        .unwrap();
    assert!(matches!(
        transcript.register_store(Box::new(TestBackend::new("jsonl"))),
        Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == "jsonl"
    ));

    // 先注册者没有指纹、后来者有。
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();
    assert!(matches!(
        transcript.register_store(Box::new(TestBackend::with_fingerprint(
            "jsonl",
            Some("config-a")
        ))),
        Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == "jsonl"
    ));
    // 三种情形下注册表都没有膨胀。
    assert_eq!(
        resolve(transcript.list_transcripts(&ListSessionsParams::default()))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn keeps_backends_of_different_kinds_and_selects_per_session() {
    let transcript = Transcript::new();
    let jsonl = TestBackend::new("jsonl");
    let sqlite = TestBackend::new("sqlite");
    let jsonl_created = Arc::clone(&jsonl.created_sessions);
    let jsonl_flushed = Arc::clone(&jsonl.flushed_sessions);
    let sqlite_created = Arc::clone(&sqlite.created_sessions);
    let sqlite_flushed = Arc::clone(&sqlite.flushed_sessions);
    transcript.register_store(Box::new(jsonl)).unwrap();
    transcript.register_store(Box::new(sqlite)).unwrap();

    let session = SessionId::from("session");
    // 新会话选型到首个候选后端，初始化成功后才登记选型。
    resolve(transcript.create_transcripts(&session, Path::new("/project"), None)).unwrap();
    assert_eq!(
        jsonl_created.lock().unwrap().as_slice(),
        std::slice::from_ref(&session)
    );
    assert!(sqlite_created.lock().unwrap().is_empty());

    // 登记后的调用按会话路由到所选后端。
    resolve(transcript.flush(&session)).unwrap();
    assert_eq!(
        jsonl_flushed.lock().unwrap().as_slice(),
        std::slice::from_ref(&session)
    );
    assert!(sqlite_flushed.lock().unwrap().is_empty());

    // 存在多个候选且会话未登记选型时无法路由。
    let unknown = SessionId::from("unknown");
    assert!(matches!(
        resolve(transcript.flush(&unknown)),
        Err(TranscriptError::BackendUnavailable { session_id }) if session_id == "unknown"
    ));
}

#[test]
fn routes_sessions_to_the_same_backend_without_prior_creation() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    let flushed_sessions = Arc::clone(&backend.flushed_sessions);
    transcript.register_store(Box::new(backend)).unwrap();

    let first = SessionId::from("first-session");
    let second = SessionId::from("second-session");
    resolve(transcript.flush(&first)).unwrap();
    resolve(transcript.flush(&second)).unwrap();

    assert_eq!(*flushed_sessions.lock().unwrap(), [first, second]);
}

#[test]
fn read_events_reports_unroutable_sessions_instead_of_an_empty_history() {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();
    transcript
        .register_store(Box::new(TestBackend::new("sqlite")))
        .unwrap();
    let session = SessionId::from("session");
    let target = TranscriptTarget::Session(session.clone());
    let params = ReadParams::default();

    // 多个候选且未登记选型：报告不可用，不得伪装成空历史。
    assert!(matches!(
        resolve(transcript.read_events(&target, &params)),
        Err(TranscriptError::BackendUnavailable { .. })
    ));

    // 登记选型后正常路由；成功但无命中才是空列表。
    resolve(transcript.create_transcripts(&session, Path::new("/project"), None)).unwrap();
    assert!(matches!(
        resolve(transcript.read_events(&target, &params)),
        Ok(records) if records.is_empty()
    ));
}

#[test]
fn delete_report_distinguishes_accepted_from_confirmed_removal() {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();
    let session = SessionId::from("session");

    // 异步分支：删除刚被受理，结果尚未确认。
    assert_eq!(
        resolve(transcript.delete_transcript(&session, false))
            .unwrap()
            .file_removed,
        None
    );
    // 同步分支：确认已移除。
    assert_eq!(
        resolve(transcript.delete_transcript(&session, true))
            .unwrap()
            .file_removed,
        Some(true)
    );
    // 没有后端承接：路由失败，不产生删除回执。
    assert!(matches!(
        resolve(Transcript::new().delete_transcript(&session, false)),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}

#[test]
fn entry_input_serializes_to_flat_camel_case_disk_shape() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    let appended = Arc::clone(&backend.appended);
    transcript.register_store(Box::new(backend)).unwrap();
    let session = SessionId::from("session");
    let input =
        EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput::User(UserEntryInput::new(
            ChainEntryInput {
                uuid: None,
                timestamp: "2026-12-01T12:00:00.000Z".into(),
                is_sidechain: false,
                cwd: "/w".into(),
                user_type: "external".into(),
                version: "1".into(),
            },
            Default::default(),
            UserMessage::from_blocks(
                MessageId::default(),
                &[MessageBlock::Text { text: "hi".into() }],
                false,
            ),
            false,
        ))));
    resolve(transcript.append_entry(&session, input, None, None)).unwrap();
    let value = appended.lock().unwrap().pop().unwrap();
    assert_eq!(value["type"], "user");
    assert_eq!(value["cwd"], "/w");
    assert_eq!(value["isSidechain"], false);
    assert_eq!(value["userType"], "external");
    // 会话归属与写入端版本由追加入口补齐。
    assert_eq!(value["sessionId"], "session");
    assert_eq!(value["version"], "1");
    // 单文本块的消息把内容写成字符串，消息协议字段都在。
    assert_eq!(value["message"]["role"], "user");
    assert_eq!(value["message"]["content"], "hi");
    assert!(value.get("chain").is_none(), "chain must be flattened");
    // RevertBoundary：anchor 保留给后端换算 parent_uuid，chain 扁平
    resolve(transcript.append_entry(
        &session,
        EntryInput::RevertBoundary(RevertBoundaryInput {
            chain: ChainEntryInput {
                uuid: None,
                timestamp: "2026-12-01T12:00:01.000Z".into(),
                is_sidechain: false,
                cwd: "/w".into(),
                user_type: "external".into(),
                version: "1".into(),
            },
            anchor: Some(RevertAnchor::Uuid("u-1".into())),
        }),
        None,
        None,
    ))
    .unwrap();
    let value = appended.lock().unwrap().pop().unwrap();
    assert_eq!(value["type"], "system");
    assert_eq!(value["subtype"], "revert_boundary");
    assert_eq!(value["anchor"]["Uuid"], "u-1");
    assert!(value.get("chain").is_none());
}

struct TestBackend {
    kind: &'static str,
    /// 配置指纹；`None` 表示后端不提供（等价于 trait 的默认实现）。
    fingerprint: Option<String>,
    created_sessions: Arc<Mutex<Vec<SessionId>>>,
    /// 每次 `create_transcripts` 的会话与落点目录。
    created_locations: Arc<Mutex<Vec<(SessionId, PathBuf)>>>,
    flushed_sessions: Arc<Mutex<Vec<SessionId>>>,
    /// 每次 `relocate_transcript` 的会话与目标工作目录。
    relocated: Arc<Mutex<Vec<(SessionId, PathBuf)>>>,
    /// 每次 `delete_transcript` 的会话。
    deleted_sessions: Arc<Mutex<Vec<SessionId>>>,
    appended: Arc<Mutex<Vec<EntryValue>>>,
    /// `read_events` 返回的固定记录，供流式读取的用例注入历史。
    read_records: Arc<Mutex<Vec<EntryRecord>>>,
    /// 每次 `read_events_stream` 的（是否反向，分块方式）：证明服务层转发了后端的流式实现。
    stream_calls: Arc<Mutex<Vec<(bool, ReadChunk)>>>,
    /// 每次 `transcript_path` 的会话、工作目录与父会话。
    located: Arc<Mutex<LocatedCalls>>,
}

/// `TestBackend::located` 的记录形态：会话、工作目录与父会话。
type LocatedCalls = Vec<(SessionId, Option<PathBuf>, Option<SessionId>)>;

impl TestBackend {
    fn new(kind: &'static str) -> Self {
        Self::with_fingerprint(kind, None)
    }

    fn with_fingerprint(kind: &'static str, fingerprint: Option<&str>) -> Self {
        Self {
            kind,
            fingerprint: fingerprint.map(str::to_owned),
            created_sessions: Arc::default(),
            created_locations: Arc::default(),
            flushed_sessions: Arc::default(),
            relocated: Arc::default(),
            deleted_sessions: Arc::default(),
            appended: Arc::default(),
            read_records: Arc::default(),
            stream_calls: Arc::default(),
            located: Arc::default(),
        }
    }
}

impl TranscriptStoreBackend for TestBackend {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn config_fingerprint(&self) -> Option<String> {
        self.fingerprint.clone()
    }

    fn create_transcripts<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: &'a Path,
        _parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        self.created_sessions
            .lock()
            .unwrap()
            .push(session_id.clone());
        self.created_locations
            .lock()
            .unwrap()
            .push((session_id.clone(), working_directory.to_path_buf()));
        Box::pin(ready(Ok(())))
    }

    fn append_entry<'a>(
        &'a self,
        _session_id: &'a SessionId,
        entry: EntryValue,
        _expected_revision: Option<Revision>,
        _operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        // 只记录契约层产出的条目 JSON，回执为占位值。
        self.appended.lock().unwrap().push(entry);
        Box::pin(ready(Ok(AppendReceipt {
            entry_seq: 1,
            revision: 1,
            receipt_id: String::new(),
            uuid: String::new(),
        })))
    }

    fn read_events<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        let records = self.read_records.lock().unwrap().clone();
        Box::pin(ready(Ok(records)))
    }

    /// 覆盖缺省实现：服务层必须把共享句柄交给后端自己的流式读取。
    fn read_events_stream<'a>(
        self: Arc<Self>,
        _target: &'a TranscriptTarget,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        self.stream_calls
            .lock()
            .unwrap()
            .push((matches!(params.direction, ReadDirection::Backward), chunk));
        let records = self.read_records.lock().unwrap().clone();
        chunked_entries_stream(records, params.direction, chunk)
    }

    fn flush<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        self.flushed_sessions
            .lock()
            .unwrap()
            .push(session_id.clone());
        Box::pin(ready(Ok(())))
    }

    /// 测试后端不做真实迁移：记录目标目录后成功返回，供路由断言。
    fn relocate_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        self.relocated
            .lock()
            .unwrap()
            .push((session_id.clone(), to_working_directory.to_path_buf()));
        Box::pin(ready(Ok(())))
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        self.deleted_sessions
            .lock()
            .unwrap()
            .push(session_id.clone());
        Box::pin(ready(Ok(DeleteReport {
            session_id: session_id.as_str().to_string(),
            unflushed_count: 0,
            // 仅在等待删除时才确认结果，异步分支尚未可知。
            file_removed: await_deletion.then_some(true),
            awaited: await_deletion,
        })))
    }

    fn list_transcripts(
        &self,
        _limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        // 每个后端一份占位摘要：list 对全部候选取并集，据此能数出注册表里的后端个数。
        Box::pin(ready(Ok(vec![TranscriptSummary {
            session_id: SessionId::from("placeholder"),
            file_size: 0,
            message_count: 0,
            first_prompt: None,
            created_at: 0,
            updated_at: 0,
        }])))
    }

    /// 给出工作目录就按它推导；没给出时只有本后端建过的会话才有文件，而且故意给相对路径，
    /// 用来验证契约层会把路径补成绝对路径。
    fn transcript_path<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: Option<&'a Path>,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Option<PathBuf>, TranscriptError>> {
        self.located.lock().unwrap().push((
            session_id.clone(),
            working_directory.map(Path::to_path_buf),
            parent_session_id.cloned(),
        ));
        let file = format!("{}.jsonl", session_id.as_str());
        let path = working_directory.map(|cwd| cwd.join(&file)).or_else(|| {
            self.created_sessions
                .lock()
                .unwrap()
                .contains(session_id)
                .then(|| PathBuf::from("created").join(&file))
        });
        Box::pin(ready(Ok(path)))
    }
}

fn resolve<T>(mut future: BoxFuture<'_, T>) -> T {
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("test backend should resolve immediately"),
    }
}

/// 同步收齐一条条目流；测试后端的读取立即就绪，挂起即视为流契约被破坏。
fn collect_stream(
    mut stream: BoxEntryStream<'_>,
) -> Vec<Result<Vec<EntryRecord>, TranscriptError>> {
    let mut context = Context::from_waker(Waker::noop());
    let mut items = Vec::new();
    loop {
        match stream.as_mut().poll_next(&mut context) {
            Poll::Ready(Some(item)) => items.push(item),
            Poll::Ready(None) => return items,
            Poll::Pending => panic!("test stream should resolve immediately"),
        }
    }
}

/// 一条只带修订号的记录：流式读取的用例只关心顺序与分块。
fn record(revision: Revision) -> EntryRecord {
    EntryRecord {
        revision,
        entry: serde_json::json!({ "revision": revision }),
        operation_id: None,
        created_at: 0,
    }
}

/// 流上每项的修订序列。
fn batches(items: Vec<Result<Vec<EntryRecord>, TranscriptError>>) -> Vec<Vec<u64>> {
    items
        .into_iter()
        .map(|batch| {
            batch
                .expect("stream item")
                .iter()
                .map(|record| record.revision)
                .collect()
        })
        .collect()
}

/// 链信息：只有 `cwd` 与时间戳在两个条目的断言里能区分开。
fn chain(cwd: &str, timestamp: &str) -> ChainEntryInput {
    ChainEntryInput {
        uuid: None,
        timestamp: timestamp.to_owned(),
        is_sidechain: false,
        cwd: cwd.to_owned(),
        user_type: "external".to_owned(),
        version: "1".to_owned(),
    }
}

/// 一条 init 条目（`type=system` + `subtype=init`）。
fn init_input(cwd: &str) -> EntryInput {
    EntryInput::SessionInit(SessionInitEntryInput {
        chain: chain(cwd, "2026-12-01T12:00:00.000Z"),
        permission_mode: Some("default".to_owned()),
        workspace_id: None,
        parent_session_id: None,
        parent_type: None,
    })
}

/// 一条可辨识的非 init 条目：回退边界。
fn boundary_input() -> EntryInput {
    EntryInput::RevertBoundary(RevertBoundaryInput {
        chain: chain("/w", "2026-12-01T12:00:01.000Z"),
        anchor: None,
    })
}

/// 一条 user 消息：首条 user 消息触发内存转录转为持久化。
fn user_prompt_input() -> EntryInput {
    EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput::User(UserEntryInput::new(
        chain("/w", "2026-12-01T12:00:02.000Z"),
        Default::default(),
        UserMessage::from_blocks(
            MessageId::default(),
            &[MessageBlock::Text { text: "hi".into() }],
            false,
        ),
        true,
    ))))
}

/// 首条 user 消息前的条目留在内存；首条 user 消息把 init、缓存条目与本次消息依次落盘。
#[test]
fn the_first_user_message_materializes_the_memory_transcript_in_order() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    let created = Arc::clone(&backend.created_locations);
    let appended = Arc::clone(&backend.appended);
    transcript.register_store(Box::new(backend)).unwrap();
    let session = SessionId::from("deferred");
    transcript.pending_inits().defer(
        &session,
        PathBuf::from("/project"),
        None,
        init_input("/project"),
    );
    // 登记本身不碰后端。
    assert!(created.lock().unwrap().is_empty());
    assert!(appended.lock().unwrap().is_empty());

    let deferred =
        resolve(transcript.append_entry(&session, boundary_input(), None, None)).unwrap();
    assert_eq!(deferred.revision, 1);
    assert!(created.lock().unwrap().is_empty());
    assert!(appended.lock().unwrap().is_empty());
    let records = resolve(transcript.read_events(
        &TranscriptTarget::Session(session.clone()),
        &ReadParams::default(),
    ))
    .unwrap();
    assert_eq!(records.len(), 2_usize);
    assert_eq!(records[0].entry["subtype"], "init");
    assert_eq!(records[1].entry["subtype"], "revert_boundary");

    let prompt =
        resolve(transcript.append_entry(&session, user_prompt_input(), None, None)).unwrap();
    let _ = prompt;
    assert_eq!(
        created.lock().unwrap().as_slice(),
        [(session.clone(), PathBuf::from("/project"))].as_slice()
    );
    let entries = appended.lock().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["subtype"], "init");
    assert_eq!(entries[0]["cwd"], "/project");
    assert_eq!(entries[1]["subtype"], "revert_boundary");
    assert_eq!(entries[2]["type"], "user");

    // 已落盘：后续写入不再重新建转录、不再补 init。
    drop(entries);
    resolve(transcript.append_entry(&session, boundary_input(), None, None)).unwrap();
    assert_eq!(created.lock().unwrap().len(), 1);
    assert_eq!(appended.lock().unwrap().len(), 4);
}

/// 待落盘会话的读、flush、迁移、删除都不建转录文件，也不报路由缺失。
#[test]
fn a_pending_session_answers_operations_without_touching_the_backend() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    let created = Arc::clone(&backend.created_locations);
    let flushed = Arc::clone(&backend.flushed_sessions);
    let relocated = Arc::clone(&backend.relocated);
    let removed = Arc::clone(&backend.deleted_sessions);
    transcript.register_store(Box::new(backend)).unwrap();
    let session = SessionId::from("pending");
    let pending = transcript.pending_inits();
    pending.defer(
        &session,
        PathBuf::from("/project"),
        None,
        init_input("/project"),
    );

    // 读：内存视图包含 init，不触碰后端。
    let records = resolve(transcript.read_events(
        &TranscriptTarget::Session(session.clone()),
        &ReadParams::default(),
    ))
    .unwrap();
    assert_eq!(records.len(), 1_usize);
    assert_eq!(records[0].entry["subtype"], "init");
    // flush / 迁移：成功且不碰后端（迁移只改登记里的落点）。
    resolve(transcript.flush(&session)).unwrap();
    resolve(transcript.relocate_transcript(&session, Path::new("/moved"))).unwrap();
    assert!(flushed.lock().unwrap().is_empty());
    assert!(relocated.lock().unwrap().is_empty());
    assert!(created.lock().unwrap().is_empty());
    // 删除：丢弃登记，删除请求照常路由到已选后端，但从未建过转录。
    let report = resolve(transcript.delete_transcript(&session, true)).unwrap();
    assert_eq!(report.session_id, session.as_str());
    assert!(!pending.is_pending(&session));
    assert_eq!(
        removed.lock().unwrap().as_slice(),
        std::slice::from_ref(&session)
    );
    assert!(created.lock().unwrap().is_empty());
}

/// 服务层的流式读取沿用 `read_events` 的路由与分块：单后端时无需先登记选型，方向决定流出顺序。
#[test]
fn read_events_stream_routes_and_chunks_by_direction() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    backend
        .read_records
        .lock()
        .unwrap()
        .extend([record(0), record(1), record(2)]);
    let stream_calls = Arc::clone(&backend.stream_calls);
    transcript.register_store(Box::new(backend)).unwrap();
    let target = TranscriptTarget::Session(SessionId::from("session"));

    let forward = collect_stream(transcript.read_events_stream(
        &target,
        ReadStreamParams::default(),
        ReadChunk::Batch(2),
    ));
    assert_eq!(batches(forward), vec![vec![0, 1], vec![2]]);

    // 反向：读取结果倒序后流出，每项一条。
    let backward = collect_stream(transcript.read_events_stream(
        &target,
        ReadStreamParams {
            direction: ReadDirection::Backward,
            ..ReadStreamParams::default()
        },
        ReadChunk::Single,
    ));
    assert_eq!(batches(backward), vec![vec![2], vec![1], vec![0]]);
    assert_eq!(
        *stream_calls.lock().unwrap(),
        vec![(false, ReadChunk::Batch(2)), (true, ReadChunk::Single)],
        "服务层应转发到后端自己的流式实现",
    );
}

/// 待落盘会话没有文件：流式读取返回内存视图而不触碰后端。
#[test]
fn read_events_stream_answers_pending_sessions_with_the_memory_view() {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();
    let session = SessionId::from("pending");
    transcript.pending_inits().defer(
        &session,
        PathBuf::from("/project"),
        None,
        init_input("/project"),
    );

    let items = collect_stream(transcript.read_events_stream(
        &TranscriptTarget::Session(session),
        ReadStreamParams::default(),
        ReadChunk::Batch(4),
    ));
    assert_eq!(items.len(), 1_usize);
    let Ok(records) = &items[0] else {
        panic!("pending memory stream should be readable");
    };
    assert_eq!(records[0].entry["subtype"], "init");
}

/// 路由不到会话时以一个 `Err` 项结束，不用空流掩盖「读不到历史」。
#[test]
fn read_events_stream_reports_unroutable_sessions_as_a_single_error_item() {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();
    transcript
        .register_store(Box::new(TestBackend::new("sqlite")))
        .unwrap();
    let session = SessionId::from("unknown");

    let items = collect_stream(transcript.read_events_stream(
        &TranscriptTarget::Session(session.clone()),
        ReadStreamParams::default(),
        ReadChunk::Single,
    ));
    assert_eq!(items.len(), 1, "读取失败只产生一个错误项");
    assert!(
        matches!(
            &items[0],
            Err(TranscriptError::BackendUnavailable { session_id }) if session_id == session.as_str()
        ),
        "got {items:?}"
    );
}

/// 多后端下待落盘会话还没有选型：删除不能因为「路由不到」失败，按「没有删除任何文件」返回。
#[test]
fn deleting_a_pending_session_succeeds_without_a_routable_backend() {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(TestBackend::new("jsonl")))
        .unwrap();
    transcript
        .register_store(Box::new(TestBackend::new("sqlite")))
        .unwrap();
    let session = SessionId::from("pending");
    let pending = transcript.pending_inits();
    pending.defer(
        &session,
        PathBuf::from("/project"),
        None,
        init_input("/project"),
    );
    let report = resolve(transcript.delete_transcript(&session, true)).unwrap();
    assert_eq!(report.file_removed, Some(false));
    assert!(!pending.is_pending(&session));
}

/// 待落盘的会话还没有文件：按登记的落点让后端推导将要落盘的路径，不建转录、不写 init。
#[test]
fn a_pending_session_gets_the_path_where_its_transcript_will_land() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    let created = Arc::clone(&backend.created_sessions);
    let located = Arc::clone(&backend.located);
    transcript.register_store(Box::new(backend)).unwrap();
    let session = SessionId::from("pending-path");
    let pending = transcript.pending_inits();
    pending.defer(
        &session,
        PathBuf::from("/project"),
        None,
        init_input("/project"),
    );

    let path = resolve(transcript.get_transcript_path(&session)).unwrap();

    // 契约层把后端给出的路径补成绝对路径（Windows 上没有盘符的 `/project/...` 不是绝对路径）。
    let expected = std::path::absolute(Path::new("/project/pending-path.jsonl")).unwrap();
    assert!(expected.is_absolute());
    assert_eq!(path, Some(expected));
    assert_eq!(
        located.lock().unwrap().as_slice(),
        [(session.clone(), Some(PathBuf::from("/project")), None)].as_slice()
    );
    assert!(
        created.lock().unwrap().is_empty(),
        "locating must not materialize the deferred init"
    );
    assert!(pending.is_pending(&session));
}

/// 已落盘的会话按会话选型路由到后端定位；后端给出相对路径时补成绝对路径。
#[test]
fn a_materialized_session_gets_an_absolute_path_from_its_backend() {
    let transcript = Transcript::new();
    let backend = TestBackend::new("jsonl");
    transcript.register_store(Box::new(backend)).unwrap();
    let session = SessionId::from("materialized-path");
    transcript.pending_inits().defer(
        &session,
        PathBuf::from("/project"),
        None,
        init_input("/project"),
    );
    resolve(transcript.append_entry(&session, user_prompt_input(), None, None)).unwrap();

    let path = resolve(transcript.get_transcript_path(&session))
        .unwrap()
        .expect("a materialized session has a transcript file");

    assert!(path.is_absolute());
    assert!(path.ends_with(Path::new("created").join("materialized-path.jsonl")));
}

/// 没有后端可路由的会话没有转录文件：不是错误，按 `None` 回答。
#[test]
fn a_session_without_a_routable_backend_has_no_transcript_path() {
    let transcript = Transcript::new();

    assert_eq!(
        resolve(transcript.get_transcript_path(&SessionId::from("unknown"))).unwrap(),
        None
    );
}
