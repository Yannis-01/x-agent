use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use context_management_contracts::BoxFuture;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, ChainEntryInput, DeleteReport, EntryInput, EntryRecord, EntryValue, MessageType,
    OperationId, ReadParams, RevertAnchor, RevertBoundaryInput, Revision, StoreError,
    TranscriptApi, TranscriptError, TranscriptMessageInput, TranscriptStoreBackend,
    TranscriptSummary, TranscriptTarget,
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
    assert_eq!(resolve(transcript.list_transcripts(None)).unwrap().len(), 1);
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
    assert_eq!(resolve(transcript.list_transcripts(None)).unwrap().len(), 1);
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
    let input = EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput {
        chain: ChainEntryInput {
            uuid: None,
            timestamp: "2026-12-01T12:00:00.000Z".into(),
            is_sidechain: false,
            cwd: "/w".into(),
            user_type: "external".into(),
            version: "1".into(),
        },
        meta: Default::default(),
        r#type: MessageType::User,
        is_meta: None,
        is_auto_wake_up: None,
        is_compact_summary: None,
        tool_use_result: None,
        is_visible_in_transcript_only: None,
        attachment: None,
        message: Some(serde_json::json!({"role":"user","content":"hi"})),
        entrypoint: None,
        team_name: None,
        agent_name: None,
        prompt_id: None,
        git_branch: None,
        slug: None,
        agent_id: None,
        source_tool_assistant_uuid: None,
    }));
    resolve(transcript.append_entry(&session, input, None, None)).unwrap();
    let value = appended.lock().unwrap().pop().unwrap();
    assert_eq!(value["type"], "user");
    assert_eq!(value["cwd"], "/w");
    assert_eq!(value["isSidechain"], false);
    assert_eq!(value["userType"], "external");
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
    flushed_sessions: Arc<Mutex<Vec<SessionId>>>,
    /// 每次 `relocate_transcript` 的会话与目标工作目录。
    relocated: Arc<Mutex<Vec<(SessionId, PathBuf)>>>,
    appended: Arc<Mutex<Vec<EntryValue>>>,
}

impl TestBackend {
    fn new(kind: &'static str) -> Self {
        Self::with_fingerprint(kind, None)
    }

    fn with_fingerprint(kind: &'static str, fingerprint: Option<&str>) -> Self {
        Self {
            kind,
            fingerprint: fingerprint.map(str::to_owned),
            created_sessions: Arc::default(),
            flushed_sessions: Arc::default(),
            relocated: Arc::default(),
            appended: Arc::default(),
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
        _working_directory: &'a Path,
        _parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        self.created_sessions
            .lock()
            .unwrap()
            .push(session_id.clone());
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
        Box::pin(ready(Ok(Vec::new())))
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
}

fn resolve<T>(mut future: BoxFuture<'_, T>) -> T {
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("test backend should resolve immediately"),
    }
}
