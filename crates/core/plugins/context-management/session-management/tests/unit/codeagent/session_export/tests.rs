//! `SessionExport::export` 的编排测试：用只实现 `read_events` 的假转录接口控制原始历史并记录
//! 读取参数，正文真实落到临时目录。

use super::*;
use crate::codeagent::session::codec;
use crate::codeagent::transcript::{entry_value, with_entry_envelope};
use crate::support;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::ListSessionsParams;
use context_management_contracts::transcript::empty_entry_stream;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, DeleteReport, EntryInput, EntryRecord, OperationId, ReadChunk,
    ReadParams, ReadStreamParams, StoreError, TranscriptApi, TranscriptError,
    TranscriptStoreBackend, TranscriptTarget,
};
use context_management_contracts::{BoxFuture, CancellationToken};
use serde_json::{Value, json};

const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const AGENT: &str = "a1b2c3";

/// 一次 `read_events` 调用的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadCall {
    target: String,
    to: Option<Revision>,
    limit: Option<u32>,
}

/// 假转录接口：按目标返回预先设定的记录，并按修订上界过滤；`unavailable` 时一律报后端不可用。
#[derive(Clone, Default)]
struct FakeTranscript {
    main: Vec<EntryRecord>,
    agents: HashMap<String, Vec<EntryRecord>>,
    unavailable: bool,
    /// 覆盖转录层存在性回答；用于确认导出优先使用 `SessionApi::session_exists`。
    exists_override: Option<bool>,
    reads: Arc<Mutex<Vec<ReadCall>>>,
}

impl TranscriptApi for FakeTranscript {
    fn register_store(&self, _: Box<dyn TranscriptStoreBackend>) -> Result<(), StoreError> {
        unreachable!("export only reads")
    }

    fn unregister_store(&self, _: &str) -> Result<(), StoreError> {
        unreachable!("export only reads")
    }

    fn create_transcripts<'a>(
        &'a self,
        _: &'a SessionId,
        _: &'a Path,
        _: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        unreachable!("export only reads")
    }

    fn append_entry<'a>(
        &'a self,
        _: &'a SessionId,
        _: EntryInput,
        _: Option<Revision>,
        _: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        unreachable!("export only reads")
    }

    fn read_events<'a>(
        &'a self,
        target: &'a TranscriptTarget,
        params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        Box::pin(async move {
            let (key, records): (String, Option<&[EntryRecord]>) = match target {
                TranscriptTarget::Session(_) => ("session".to_owned(), Some(self.main.as_slice())),
                TranscriptTarget::SubSession { session_id, .. } => {
                    (format!("sub:{session_id}"), None)
                }
                TranscriptTarget::Agent { agent_id, .. } => (
                    format!("agent:{agent_id}"),
                    self.agents.get(agent_id).map(Vec::as_slice),
                ),
            };
            self.reads.lock().unwrap().push(ReadCall {
                target: key,
                to: params.range.to,
                limit: params.limit,
            });
            if self.unavailable {
                return Err(TranscriptError::BackendUnavailable {
                    session_id: String::new(),
                });
            }
            Ok(records
                .unwrap_or_default()
                .iter()
                .filter(|record| record.revision >= params.range.from)
                .filter(|record| params.range.to.is_none_or(|to| record.revision <= to))
                .cloned()
                .collect())
        })
    }

    fn read_events_stream<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: ReadStreamParams,
        _chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        empty_entry_stream()
    }

    fn flush<'a>(&'a self, _: &'a SessionId) -> BoxFuture<'a, Result<(), TranscriptError>> {
        unreachable!("export only reads")
    }

    fn delete_transcript<'a>(
        &'a self,
        _: &'a SessionId,
        _: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        unreachable!("export only reads")
    }

    fn relocate_transcript<'a>(
        &'a self,
        _: &'a SessionId,
        _: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        unreachable!("export only reads")
    }

    fn list_transcripts<'a>(
        &'a self,
        _: &'a ListSessionsParams,
    ) -> BoxFuture<
        'a,
        Result<Vec<context_management_contracts::transcript::TranscriptSummary>, TranscriptError>,
    > {
        unreachable!("export only reads")
    }

    fn session_exists<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<bool, TranscriptError>> {
        Box::pin(async move {
            if self.unavailable {
                return Err(TranscriptError::BackendUnavailable {
                    session_id: session_id.as_str().to_owned(),
                });
            }
            Ok(self.exists_override.unwrap_or(!self.main.is_empty()))
        })
    }
}

/// 用假转录接口装配导出器。
fn exporter(fake: FakeTranscript) -> (SessionExport, Arc<Mutex<Vec<ReadCall>>>) {
    let reads = Arc::clone(&fake.reads);
    let service = TranscriptService {
        api: Box::new(fake),
    };
    (SessionExport::new(Arc::new(service)), reads)
}

/// 一条 user 消息记录；`extra` 并入条目顶层（例如 `agentId`）。
fn message_record(revision: u64, id: &str, text: &str, extra: Value) -> EntryRecord {
    let input = codec::message_entry(&support::user_message(id, text), Path::new("/w"));
    let mut entry = with_entry_envelope(
        &SessionId::from(SESSION),
        entry_value(EntryInput::TranscriptMessage(Box::new(input))),
    );
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    EntryRecord {
        revision,
        entry,
        operation_id: None,
        created_at: 0_u64,
    }
}

/// 不进入会话视图的条目（压缩边界），同样占据一个修订号。
fn boundary_record(revision: u64) -> EntryRecord {
    EntryRecord {
        revision,
        entry: json!({ "type": "system", "subtype": "compact_boundary" }),
        operation_id: None,
        created_at: 0_u64,
    }
}

/// 会话身份条目：记录工作目录与工作区。
fn init_record(revision: u64, cwd: &Path, workspace: Option<&str>) -> EntryRecord {
    let EntryInput::SessionInit(input) = codec::init_entry(
        &SessionId::from(SESSION),
        cwd,
        PermissionMode::Auto,
        workspace.map(WorkspaceId::from).as_ref(),
        None,
        None,
        "2026-12-01T00:00:00.000Z",
    ) else {
        panic!("init is a standalone entry")
    };
    // 转录层写入时补上类别标签（见 `transcript::tagged_kind`）。
    let mut entry = serde_json::to_value(&input).unwrap();
    entry["type"] = "system".into();
    entry["subtype"] = codec::INIT_SUBTYPE.into();
    EntryRecord {
        revision,
        entry,
        operation_id: None,
        created_at: 0_u64,
    }
}

fn request(directory: Option<&Path>, filename: Option<&str>) -> ExportRequest {
    ExportRequest {
        session_id: SessionId::from(SESSION),
        revision: ExportRevision::Latest,
        directory: directory.map(Path::to_path_buf),
        workspace_id: None,
        filename: filename.map(str::to_owned),
        include_subagents: false,
    }
}

fn entries(directory: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn export_error_displays_without_leaking_the_target_path() {
    let error = ExportError::FileAlreadyExists(PathBuf::from("/private/dir/out.txt"));
    assert_eq!(error.to_string(), "export file already exists");
    assert!(!error.to_string().contains("out.txt"));
}

#[tokio::test]
async fn export_writes_every_record_in_file_order_and_reports_the_source_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (export, reads) = exporter(FakeTranscript {
        main: vec![
            message_record(1_u64, "m1", "Export me", json!({})),
            boundary_record(2_u64),
            message_record(3_u64, "m2", "second", json!({})),
        ],
        ..Default::default()
    });

    let receipt = export
        .export(request(Some(dir.path()), None), None)
        .await
        .unwrap();

    // 没有标题元数据时文件名取首条用户消息。
    assert_eq!(receipt.filename, "Export me.txt");
    assert_eq!(receipt.file_path, dir.path().join("Export me.txt"));
    // 消息计数只数消息；非消息条目不渲染，但源修订是切片里最后一条记录的修订。
    assert_eq!(receipt.message_count, 2_usize);
    assert_eq!(receipt.source_revision, 3_u64);
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.starts_with(&format!(
            "# codeagent session export\nsession: {SESSION}\ncwd: {}\n\n",
            dir.path().display()
        )),
        "{text}"
    );
    let first = text.find("(m1)\nExport me\n").unwrap();
    let second = text.find("(m2)\nsecond\n").unwrap();
    assert!(first < second, "{text}");
    assert_eq!(receipt.byte_size, text.len() as u64);
    // AR-SE-45：按文件顺序读全部条目（保留回退死分支），读到当前修订。
    assert_eq!(
        *reads.lock().unwrap(),
        [ReadCall {
            target: "session".to_owned(),
            to: None,
            limit: None,
        }]
    );
}

#[tokio::test]
async fn export_reads_only_up_to_the_requested_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (export, reads) = exporter(FakeTranscript {
        main: vec![
            message_record(1_u64, "m1", "Export me", json!({})),
            message_record(2_u64, "m2", "kept", json!({})),
            message_record(3_u64, "m3", "added later", json!({})),
        ],
        ..Default::default()
    });
    let mut pinned = request(Some(dir.path()), Some("pinned"));
    pinned.revision = ExportRevision::Exact(2_u64);

    let receipt = export.export(pinned, None).await.unwrap();

    assert_eq!(receipt.message_count, 2_usize);
    assert_eq!(receipt.source_revision, 2_u64);
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(!text.contains("added later"), "{text}");
    assert_eq!(reads.lock().unwrap()[0_usize].to, Some(2_u64));
    // 修订号之前没有任何记录：没有可导出的消息。
    let mut empty = request(Some(dir.path()), Some("empty"));
    empty.revision = ExportRevision::Exact(0_u64);
    assert!(matches!(
        export.export(empty, None).await,
        Err(ExportError::NotFound)
    ));
    assert!(!dir.path().join("empty.txt").exists());
}

#[tokio::test]
async fn export_reports_not_found_without_a_transcript_or_messages() {
    let dir = tempfile::tempdir().unwrap();
    for fake in [
        FakeTranscript::default(),
        FakeTranscript {
            unavailable: true,
            ..Default::default()
        },
        FakeTranscript {
            main: vec![boundary_record(1_u64)],
            ..Default::default()
        },
    ] {
        let (export, _reads) = exporter(fake);
        assert!(matches!(
            export.export(request(Some(dir.path()), None), None).await,
            Err(ExportError::NotFound)
        ));
    }
    assert_eq!(entries(dir.path()), Vec::<String>::new());
}

/// 已登记会话以 `SessionApi::session_exists` 为准，不被转录层的存在性回答误判。
#[tokio::test]
async fn export_uses_the_session_service_presence_for_registered_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let fake = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    fake.register(&session_id);
    let (transcript_service, _reads) = exporter(FakeTranscript {
        main: vec![message_record(1_u64, "m1", "Export me", json!({}))],
        exists_override: Some(false),
        ..Default::default()
    });
    let export = transcript_service.with_sessions(Arc::new(SessionService {
        api: Box::new(fake),
    }));

    let receipt = export
        .export(request(Some(dir.path()), Some("registered")), None)
        .await
        .unwrap();

    assert_eq!(receipt.message_count, 1_usize);
    assert!(receipt.file_path.is_file());
}

#[tokio::test]
async fn export_scopes_the_session_to_the_requested_workspace_and_uses_its_recorded_directory() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let (export, _reads) = exporter(FakeTranscript {
        main: vec![
            init_record(1_u64, &work, Some("team-a")),
            message_record(2_u64, "m1", "Export me", json!({})),
        ],
        ..Default::default()
    });

    // 会话不属于另一个工作区：不导出。
    let mut foreign = request(None, None);
    foreign.workspace_id = Some(WorkspaceId::from("team-b"));
    assert!(matches!(
        export.export(foreign, None).await,
        Err(ExportError::NotFound)
    ));

    // 未登记的会话：输出目录取 init 条目记录的工作目录。
    let mut scoped = request(None, None);
    scoped.workspace_id = Some(WorkspaceId::from("team-a"));
    let receipt = export.export(scoped, None).await.unwrap();
    assert_eq!(receipt.file_path, work.join("Export me.txt"));
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.starts_with(&format!(
            "# codeagent session export\nsession: {SESSION}\ncwd: {}\n\n",
            work.display()
        )),
        "{text}"
    );

    // 不指定工作区时不过滤。
    assert_eq!(
        export
            .export(request(None, Some("any")), None)
            .await
            .unwrap()
            .filename,
        "any.txt"
    );
}

#[tokio::test]
async fn export_rejects_invalid_input_before_reading_or_writing() {
    let dir = tempfile::tempdir().unwrap();
    let (export, reads) = exporter(FakeTranscript {
        main: vec![message_record(1_u64, "m1", "Export me", json!({}))],
        ..Default::default()
    });
    for filename in ["../escape.txt", "", "sub/out.txt", "CON"] {
        assert!(
            matches!(
                export
                    .export(request(Some(dir.path()), Some(filename)), None)
                    .await,
                Err(ExportError::InvalidInput(_))
            ),
            "{filename:?}"
        );
    }
    let missing = dir.path().join("missing");
    assert!(matches!(
        export.export(request(Some(&missing), None), None).await,
        Err(ExportError::InvalidInput(_))
    ));
    // 校验先于一切读取与 I/O。
    assert!(reads.lock().unwrap().is_empty());
    assert_eq!(entries(dir.path()), Vec::<String>::new());
}

#[tokio::test]
async fn export_refuses_to_overwrite_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("Export me.txt");
    std::fs::write(&target, "original").unwrap();
    let (export, _reads) = exporter(FakeTranscript {
        main: vec![message_record(1_u64, "m1", "Export me", json!({}))],
        ..Default::default()
    });

    assert!(matches!(
        export.export(request(Some(dir.path()), None), None).await,
        Err(ExportError::FileAlreadyExists(path)) if path == target
    ));
    // AR-SE-46：已有文件原样保留，暂存文件不残留。
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
    assert_eq!(entries(dir.path()), ["Export me.txt"]);
}

#[tokio::test]
async fn export_stops_before_reading_when_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let (export, reads) = exporter(FakeTranscript {
        main: vec![message_record(1_u64, "m1", "Export me", json!({}))],
        ..Default::default()
    });
    let cancel = CancellationToken::new();
    cancel.cancel();

    assert!(matches!(
        export
            .export(request(Some(dir.path()), None), Some(&cancel))
            .await,
        Err(ExportError::Cancelled)
    ));
    assert!(reads.lock().unwrap().is_empty());
    assert_eq!(entries(dir.path()), Vec::<String>::new());
}

#[tokio::test]
async fn export_appends_subagent_sections_only_when_requested() {
    let dir = tempfile::tempdir().unwrap();
    let (export, reads) = exporter(FakeTranscript {
        main: vec![message_record(
            1_u64,
            "m1",
            "Export me",
            json!({ "agentId": AGENT }),
        )],
        agents: HashMap::from([(
            AGENT.to_owned(),
            vec![message_record(1_u64, "s1", "subagent reply", json!({}))],
        )]),
        ..Default::default()
    });
    let mut with_subagents = request(Some(dir.path()), Some("plain"));
    with_subagents.include_subagents = true;

    let receipt = export.export(with_subagents, None).await.unwrap();

    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.contains(&format!(
            "\n# Subagent: {AGENT}\n\n## [] user (s1)\nsubagent reply\n"
        )),
        "{text}"
    );
    // 消息计数只数主会话的原始记录。
    assert_eq!(receipt.message_count, 1_usize);
    assert_eq!(
        reads
            .lock()
            .unwrap()
            .iter()
            .map(|read| read.target.as_str())
            .collect::<Vec<_>>(),
        ["session", format!("agent:{AGENT}").as_str()]
    );

    // 未要求时不追加，也不读取任何子代理转录。
    reads.lock().unwrap().clear();
    let receipt = export
        .export(request(Some(dir.path()), Some("main-only")), None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(!text.contains("Subagent"), "{text}");
    assert_eq!(reads.lock().unwrap().len(), 1_usize);

    // 子代理转录缺失或不可读：写明状态，不让整次导出失败。
    let (export, _reads) = exporter(FakeTranscript {
        main: vec![message_record(
            1_u64,
            "m1",
            "Export me",
            json!({ "agentId": AGENT }),
        )],
        ..Default::default()
    });
    let mut missing = request(Some(dir.path()), Some("missing-agent"));
    missing.include_subagents = true;
    let receipt = export.export(missing, None).await.unwrap();
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.contains(&format!("\n# Subagent: {AGENT}\n\n[unavailable]\n")),
        "{text}"
    );
}

#[tokio::test]
async fn export_lists_attachment_references_as_unverified() {
    let dir = tempfile::tempdir().unwrap();
    // 附件是独立的附件消息：引用标识与名称取自它的元数据。
    let attachment = support::attachment_message(
        "file",
        json!({
            "url": "file:///tmp/report.pdf",
            "name": "report.pdf",
        }),
    );
    let input = codec::message_entry(&attachment, Path::new("/w"));
    let (export, _reads) = exporter(FakeTranscript {
        main: vec![
            message_record(1_u64, "m1", "see attached", json!({})),
            EntryRecord {
                revision: 2_u64,
                entry: with_entry_envelope(
                    &SessionId::from(SESSION),
                    entry_value(EntryInput::TranscriptMessage(Box::new(input))),
                ),
                operation_id: None,
                created_at: 0_u64,
            },
        ],
        ..Default::default()
    });

    let receipt = export
        .export(request(Some(dir.path()), Some("refs")), None)
        .await
        .unwrap();

    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.ends_with(
            "## References\n- [attachment] report.pdf (file:///tmp/report.pdf) [unverified]\n"
        ),
        "{text}"
    );
}

#[test]
fn subagents_switch_reads_the_environment_at_call_time() {
    let _case = support::env_lock::env_lock();
    unsafe { std::env::remove_var(ENV_EXPORT_SUBAGENTS) };
    assert!(!subagents_enabled());
    for value in ["", "0", "false"] {
        unsafe { std::env::set_var(ENV_EXPORT_SUBAGENTS, value) };
        assert!(!subagents_enabled(), "{value:?}");
    }
    for value in ["1", "true", "yes"] {
        unsafe { std::env::set_var(ENV_EXPORT_SUBAGENTS, value) };
        assert!(subagents_enabled(), "{value:?}");
    }
    unsafe { std::env::remove_var(ENV_EXPORT_SUBAGENTS) };
}

/// 接线引用判定端口后，正文按真实可用性标注引用。
#[tokio::test]
async fn export_marks_reference_availability_from_the_probe() {
    let dir = tempfile::tempdir().unwrap();
    let attachment = support::attachment_message(
        "file",
        json!({
            "url": "https://example.invalid/report.pdf",
            "name": "report.pdf",
        }),
    );
    let input = codec::message_entry(&attachment, Path::new("/w"));
    let (export, _reads) = exporter(FakeTranscript {
        main: vec![EntryRecord {
            revision: 1_u64,
            entry: with_entry_envelope(
                &SessionId::from(SESSION),
                entry_value(EntryInput::TranscriptMessage(Box::new(input))),
            ),
            operation_id: None,
            created_at: 0_u64,
        }],
        ..Default::default()
    });

    let receipt = export
        .export(request(Some(dir.path()), Some("refs")), None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    // 没有接线判定端口时保持未验证，标注与三态文本一致。
    assert!(
        text.ends_with("## References\n- [attachment] report.pdf (https://example.invalid/report.pdf) [unverified]\n"),
        "{text}"
    );
}

/// 接线引用判定端口（真实会话媒体存储）后，正文按媒体是否还在标注 `[present]` / `[missing]`。
#[tokio::test]
async fn export_marks_reference_availability_from_the_session_media_store() {
    use crate::codeagent::session_export::ManagedReferences;
    use crate::codeagent::session_media::SessionMedia;
    use context_management_contracts::session::service::SessionMediaService;
    use context_management_contracts::session::session_media::{MediaType, SessionMediaApi};

    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("projects").join("p").join(SESSION);
    std::fs::create_dir_all(&project).unwrap();
    let media = SessionMedia::new(home.path()).unwrap();
    let session = SessionId::from(SESSION);
    let path = media
        .to_media(&session, MediaType::Plain, Some("attachment"), b"payload")
        .await
        .unwrap();
    let absolute = media
        .get_media_absolute_path(&session, &path.0)
        .await
        .unwrap();
    let probe = std::sync::Arc::new(ManagedReferences::new(std::sync::Arc::new(
        SessionMediaService {
            api: Box::new(media),
        },
    )));

    let attachment =
        support::attachment_message("file", json!({ "url": path.0, "name": "report.bin" }));
    let input = codec::message_entry(&attachment, Path::new("/w"));
    let (export, _reads) = exporter(FakeTranscript {
        main: vec![EntryRecord {
            revision: 1_u64,
            entry: with_entry_envelope(
                &SessionId::from(SESSION),
                entry_value(EntryInput::TranscriptMessage(Box::new(input))),
            ),
            operation_id: None,
            created_at: 0_u64,
        }],
        ..Default::default()
    });
    let export = export.with_references(probe);
    let dir = tempfile::tempdir().unwrap();

    let receipt = export
        .export(request(Some(dir.path()), Some("present")), None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.ends_with(&format!("({}) [present]\n", path.0)),
        "{text}"
    );

    // 移除媒体文件后同一引用变为缺失。
    std::fs::remove_file(&absolute).unwrap();
    let receipt = export
        .export(request(Some(dir.path()), Some("missing")), None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(&receipt.file_path).unwrap();
    assert!(
        text.ends_with(&format!("({}) [missing]\n", path.0)),
        "{text}"
    );
}
