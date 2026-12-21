//! 兼容插槽：每个会话级接口执行前先看主后端是否持有该会话，没有就由插槽翻译并导入主后端，
//! 之后一切经主后端完成；列表以主后端为准合并插槽的列表；转换不改动插槽里的旧数据。
//! 会话存在性检查（`session_exists`）走同一条导入路径，并在 `Session` 一侧与进程内登记合并判定。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::Session;
use codeagent_plugin_session_management::codeagent::session::codec::init_entry;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::transcript::transcript::{
    ChainEntryInput, EntryInput, EntryRecord, ReadParams, StoreError, TranscriptApi,
    TranscriptError, TranscriptMessageInput, TranscriptTarget, UserEntryInput, UserMessage,
};
use context_management_contracts::transcript::{UserEntryInputExt, UserMessageExt};
use context_management_contracts::{session::MessageBlock, session::MessageId};
use core_contracts::SessionId;
use futures_executor::block_on;

use crate::support::{
    self, FakeCompatSlot, InMemoryBackend, RecordingEventSink, legacy_init, legacy_user,
};
use context_management_contracts::session::SessionApi;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::transcript::service::TranscriptService;

const LEGACY_KIND: &str = "legacy-jsonl";

fn session(id: &str) -> SessionId {
    SessionId::from(id)
}

/// 旧存储里的一条用户消息。
/// 旧存储里的会话 init 条目。
/// 写入主后端的一条用户消息。
fn user_entry(text: &str) -> EntryInput {
    let chain = ChainEntryInput {
        uuid: None,
        timestamp: String::new(),
        is_sidechain: false,
        cwd: String::new(),
        user_type: String::new(),
        version: String::new(),
    };
    let message = UserMessage::from_blocks(
        MessageId::default(),
        &[MessageBlock::Text {
            text: text.to_owned(),
        }],
        false,
    );
    EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput::User(UserEntryInput::new(
        chain,
        Default::default(),
        message,
        true,
    ))))
}

fn read(transcript: &Transcript, id: &str) -> Result<Vec<EntryRecord>, TranscriptError> {
    block_on(transcript.read_events(
        &TranscriptTarget::Session(session(id)),
        &ReadParams::default(),
    ))
}

/// 一个内存主后端加一个兼容插槽的转录端口。
fn transcript_with(primary: &InMemoryBackend, slot: &FakeCompatSlot) -> Transcript {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(primary.clone()))
        .unwrap();
    transcript
        .register_compat_store(Box::new(slot.clone()))
        .unwrap();
    transcript
}

fn listed_ids(transcript: &Transcript, limit: Option<u32>) -> Vec<String> {
    block_on(transcript.list_transcripts(limit))
        .unwrap()
        .into_iter()
        .map(|summary| summary.session_id.as_str().to_owned())
        .collect()
}

/// 列表取主后端与插槽的并集；同一会话以主后端的摘要为准，插槽的只补充主后端没有的会话。
#[test]
fn listing_merges_compat_slots_and_the_primary_backend_overrides_the_same_session() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("shared", 99, vec![legacy_user("legacy copy")]);
    slot.holds("legacy-only", 5, vec![legacy_user("legacy only")]);
    let primary = InMemoryBackend::new();
    primary.seed(&session("shared"), vec![legacy_user("primary copy")]);
    primary.touch(&session("shared"), 10);
    let transcript = transcript_with(&primary, &slot);

    let listed = block_on(transcript.list_transcripts(None)).unwrap();

    let ids: Vec<&str> = listed
        .iter()
        .map(|summary| summary.session_id.as_str())
        .collect();
    assert_eq!(ids, ["shared", "legacy-only"]);
    assert_eq!(listed[0].message_count, 1);
    assert_eq!(listed[0].updated_at, 10);
}

/// `limit` 作用在合并去重之后。
#[test]
fn listing_applies_the_limit_after_merging() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("b", 5, vec![legacy_user("b")]);
    slot.holds("c", 1, vec![legacy_user("c")]);
    let primary = InMemoryBackend::new();
    primary.seed(&session("a"), vec![legacy_user("a")]);
    primary.touch(&session("a"), 10);
    let transcript = transcript_with(&primary, &slot);

    assert_eq!(listed_ids(&transcript, Some(2)), ["a", "b"]);
}

/// 主后端没有的会话，第一次读取就由插槽翻译并导入主后端，读到的就是导入后的记录。
#[test]
fn reading_a_session_only_a_compat_slot_holds_imports_it_into_the_primary_backend() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    let records = read(&transcript, "legacy").unwrap();

    assert_eq!(records.len(), 2);
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
    assert_eq!(primary.created(), vec![session("legacy")]);
    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
}

/// 导入只发生一次：之后的读写都落在主后端，不再经过插槽。
#[test]
fn an_imported_session_is_served_by_the_primary_backend_afterwards() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    read(&transcript, "legacy").unwrap();

    block_on(transcript.append_entry(&session("legacy"), user_entry("more"), None, None)).unwrap();

    assert_eq!(primary.entries(&session("legacy")).len(), 3);
    assert_eq!(read(&transcript, "legacy").unwrap().len(), 3);
    assert_eq!(slot.translate_calls().len(), 1);
}

/// 没有插槽承接的会话仍按路由缺失答复，主后端上不会留下空转录。
#[test]
fn a_session_no_slot_supports_stays_backend_unavailable() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(matches!(
        read(&transcript, "unknown"),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
    assert!(primary.created().is_empty());
}

/// 新会话照常落在主后端：插槽已注册不改变新会话的选型。
#[test]
fn creating_a_new_session_still_lands_on_the_primary_backend() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    block_on(transcript.create_transcripts(&session("fresh"), Path::new("/project"), None))
        .unwrap();

    assert_eq!(primary.created(), vec![session("fresh")]);
    assert!(slot.translate_calls().is_empty());
}

/// 导入中途失败时原样报错，主后端上的半成品不会被当成完整转录；故障排除后再次访问从断点续传，
/// 不产生重复条目。
#[test]
fn a_failed_import_is_not_served_as_complete_and_resumes_on_retry() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("a"), legacy_user("b")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    primary.fail_append_after(2);

    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::IoError { .. })
    ));
    // 故障还在：再次读取仍然失败，而不是把半成品当成完整转录返回。
    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::IoError { .. })
    ));
    assert_eq!(slot.translate_calls().len(), 2);

    primary.fail_append(false);
    let records = read(&transcript, "legacy").unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(primary.entries(&session("legacy")).len(), 3);
}

/// 翻译结果为空视为插槽故障：报错，且不在主后端上留下空转录。
#[test]
fn an_empty_translation_is_rejected_without_creating_a_transcript() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, Vec::new());
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::BackendError { .. })
    ));
    assert!(primary.created().is_empty());
}

/// 多个插槽都能承接时，按注册顺序取第一个。
#[test]
fn the_first_registered_compatible_slot_translates_the_session() {
    let first = FakeCompatSlot::new("legacy-a");
    let second = FakeCompatSlot::new("legacy-b");
    first.holds("legacy", 5, vec![legacy_user("from a")]);
    second.holds("legacy", 5, vec![legacy_user("from b")]);
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(InMemoryBackend::new()))
        .unwrap();
    transcript
        .register_compat_store(Box::new(first.clone()))
        .unwrap();
    transcript
        .register_compat_store(Box::new(second.clone()))
        .unwrap();

    let records = read(&transcript, "legacy").unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(first.translate_calls(), vec![session("legacy")]);
    assert!(second.translate_calls().is_empty());
}

/// 同类插槽重复注册被拒绝；撤销后它不再出现在列表里，也不再承接回退。
#[test]
fn compat_slots_are_deduplicated_by_kind_and_unregistered_by_kind() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![legacy_user("hello")]);
    let transcript = transcript_with(&InMemoryBackend::new(), &slot);
    assert!(matches!(
        transcript.register_compat_store(Box::new(FakeCompatSlot::new(LEGACY_KIND))),
        Err(StoreError::AlreadyRegistered { backend_kind }) if backend_kind == LEGACY_KIND
    ));

    transcript.unregister_compat_store(LEGACY_KIND).unwrap();

    assert!(listed_ids(&transcript, None).is_empty());
    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}

/// 同类插槽以相同配置指纹重复注册是幂等的：返回成功且先注册者保留。
#[test]
fn re_registering_a_compat_slot_with_an_identical_fingerprint_keeps_the_first() {
    let first = FakeCompatSlot::with_fingerprint(LEGACY_KIND, Some("config-a"));
    first.holds("legacy", 5, vec![legacy_user("from first")]);
    let transcript = transcript_with(&InMemoryBackend::new(), &first);
    let again = FakeCompatSlot::with_fingerprint(LEGACY_KIND, Some("config-a"));
    again.holds("legacy", 5, vec![legacy_user("from again")]);

    transcript
        .register_compat_store(Box::new(again.clone()))
        .unwrap();
    let records = read(&transcript, "legacy").unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(first.translate_calls(), vec![session("legacy")]);
    assert!(again.translate_calls().is_empty());
}

/// 只在插槽里存在的会话，排空与迁移前同样先导入主后端，再由主后端完成。
#[test]
fn flushing_and_relocating_a_session_only_a_slot_holds_imports_it_first() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    block_on(transcript.flush(&session("legacy"))).unwrap();
    block_on(transcript.relocate_transcript(&session("legacy"), Path::new("/moved"))).unwrap();

    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
}

/// 插槽不清除旧数据时，删除只在插槽里的会话直接报错：不翻译、不导入、不留记录，会话仍在插槽里。
#[test]
fn deleting_a_session_a_slot_cannot_clear_fails_without_importing() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![legacy_user("hello")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    let error = block_on(transcript.delete_transcript(&session("legacy"), false)).unwrap_err();

    assert!(matches!(error, TranscriptError::BackendError { .. }));
    assert!(slot.translate_calls().is_empty());
    assert!(primary.created().is_empty());
    assert_eq!(slot.held_entries("legacy"), vec![legacy_user("hello")]);
    assert_eq!(listed_ids(&transcript, None), ["legacy"]);
}

/// 插槽能清除旧数据时，删除只在插槽里、从未导入的会话会让插槽清掉旧数据：不翻译、不导入，
/// 插槽不再持有它；换一个新的转录端口（相当于重启后）它也不会再出现在列表里。
#[test]
fn deleting_a_session_a_slot_holds_removes_its_legacy_data_without_importing() {
    let slot = FakeCompatSlot::new(LEGACY_KIND).deletes_legacy();
    slot.holds("legacy", 5, vec![legacy_user("hello")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    block_on(transcript.delete_transcript(&session("legacy"), false)).unwrap();

    assert_eq!(slot.delete_calls(), [session("legacy")]);
    assert!(slot.translate_calls().is_empty());
    assert!(primary.created().is_empty());
    assert!(slot.held_entries("legacy").is_empty());
    assert!(listed_ids(&transcript, None).is_empty());
    assert!(!block_on(transcript.session_exists(&session("legacy"))).unwrap());
    assert!(listed_ids(&transcript_with(&InMemoryBackend::new(), &slot), None).is_empty());
}

/// 插槽清除旧数据失败时错误原样返回，会话仍在插槽里、仍在列表里。
#[test]
fn a_failed_legacy_delete_is_reported_and_the_session_stays() {
    let slot = FakeCompatSlot::new(LEGACY_KIND).fails_legacy_delete();
    slot.holds("legacy", 5, vec![legacy_user("hello")]);
    let transcript = transcript_with(&InMemoryBackend::new(), &slot);

    let error = block_on(transcript.delete_transcript(&session("legacy"), false)).unwrap_err();

    assert!(matches!(error, TranscriptError::IoError { .. }));
    assert_eq!(slot.delete_calls(), [session("legacy")]);
    assert_eq!(slot.held_entries("legacy"), [legacy_user("hello")]);
    assert_eq!(listed_ids(&transcript, None), ["legacy"]);
    assert!(slot.translate_calls().is_empty());
}

/// 插槽仍持有已导入会话的旧数据且不清除时，删除报错，主后端上的转录保持原样。
#[test]
fn deleting_an_imported_session_fails_while_the_slot_keeps_its_legacy_data() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    read(&transcript, "legacy").unwrap();

    let error = block_on(transcript.delete_transcript(&session("legacy"), true)).unwrap_err();

    assert!(matches!(error, TranscriptError::BackendError { .. }));
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
    assert_eq!(listed_ids(&transcript, None), ["legacy"]);
    assert_eq!(slot.translate_calls().len(), 1);
}

/// 插槽清除旧数据后，已导入的会话可以删除：主后端上的转录与插槽里的旧数据一起清掉。
#[test]
fn deleting_an_imported_session_removes_the_transcript_once_the_slot_clears_its_legacy_data() {
    let slot = FakeCompatSlot::new(LEGACY_KIND).deletes_legacy();
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    read(&transcript, "legacy").unwrap();

    let report = block_on(transcript.delete_transcript(&session("legacy"), true)).unwrap();

    assert_eq!(report.file_removed, Some(true));
    assert!(primary.entries(&session("legacy")).is_empty());
    assert!(slot.held_entries("legacy").is_empty());
    assert!(listed_ids(&transcript, None).is_empty());
    assert!(!block_on(transcript.session_exists(&session("legacy"))).unwrap());
}

/// `list_session_ids` 同时汇总插槽持有的会话，插槽已清除旧数据的会话不再出现（内存主后端不枚举
/// 会话 ID）。
#[test]
fn listing_session_ids_includes_sessions_held_by_slots() {
    let slot = FakeCompatSlot::new(LEGACY_KIND).deletes_legacy();
    slot.holds("legacy", 5, vec![legacy_user("hello")]);
    slot.holds("deleted", 5, vec![legacy_user("gone")]);
    let transcript = transcript_with(&InMemoryBackend::new(), &slot);
    block_on(transcript.delete_transcript(&session("deleted"), false)).unwrap();

    let ids = block_on(transcript.list_session_ids()).unwrap();

    assert_eq!(ids, [session("legacy")]);
}

/// 转换只经主后端的写入路径新增转录：插槽里的旧数据原样保留，主后端拿到的正是翻译结果
/// （会话归属与链字段由主后端按普通写入补全）。
#[test]
fn conversion_only_writes_to_the_primary_and_leaves_the_slot_untouched() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("a"), legacy_user("b")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    let held = slot.held_entries("legacy");

    read(&transcript, "legacy").unwrap();

    let stored = primary.entries(&session("legacy"));

    assert_eq!(slot.held_entries("legacy"), held);
    assert_eq!(stored.len(), held.len());
    for (stored, held) in stored.iter().zip(&held) {
        assert_eq!(stored["type"], held["type"]);
        assert_eq!(stored["message"], held["message"]);
    }
}

/// 待落盘的会话已经创建，只是还没写盘：算存在，不惊动主后端和插槽。
#[test]
fn a_pending_session_exists_without_touching_any_backend() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    let fresh = session("fresh");
    transcript.pending_inits().defer(
        &fresh,
        PathBuf::from("/project"),
        None,
        init_entry(
            &fresh,
            Path::new("/project"),
            PermissionMode::Default,
            None,
            None,
            None,
            "",
        ),
    );

    assert!(block_on(transcript.session_exists(&fresh)).unwrap());
    assert!(slot.translate_calls().is_empty());
    assert!(primary.created().is_empty());
}

/// 只在插槽里的会话：存在性检查触发翻译与导入，导入完成即回答存在；之后的检查直接命中主后端，
/// 不再经过插槽。
#[test]
fn a_session_only_a_slot_holds_exists_once_it_is_imported() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(block_on(transcript.session_exists(&session("legacy"))).unwrap());

    assert_eq!(primary.entries(&session("legacy")).len(), 2);
    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert!(block_on(transcript.session_exists(&session("legacy"))).unwrap());
    assert_eq!(slot.translate_calls().len(), 1);
}

/// 主后端与插槽都没有的会话不存在：检查不在主后端上留下转录，也不触发翻译。
#[test]
fn a_session_nothing_holds_does_not_exist() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![legacy_user("hello")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(!block_on(transcript.session_exists(&session("unknown"))).unwrap());
    assert!(primary.created().is_empty());
    assert!(slot.translate_calls().is_empty());
}

/// 插槽清除旧数据后，被删除的会话不再存在，存在性检查也不会把它重新导入。
#[test]
fn a_deleted_session_only_a_slot_holds_no_longer_exists() {
    let slot = FakeCompatSlot::new(LEGACY_KIND).deletes_legacy();
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    block_on(transcript.delete_transcript(&session("legacy"), false)).unwrap();

    assert!(!block_on(transcript.session_exists(&session("legacy"))).unwrap());
    assert!(slot.translate_calls().is_empty());
    assert!(primary.created().is_empty());
}

/// 导入失败原样报错，不以「不存在」掩盖故障；故障排除后再次检查完成导入。
#[test]
fn a_failed_import_is_reported_instead_of_answering_no() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("a"), legacy_user("b")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    primary.fail_append_after(2);

    assert!(matches!(
        block_on(transcript.session_exists(&session("legacy"))),
        Err(TranscriptError::IoError { .. })
    ));

    primary.fail_append(false);
    assert!(block_on(transcript.session_exists(&session("legacy"))).unwrap());
    assert_eq!(primary.entries(&session("legacy")).len(), 3);
}

/// 定位转录文件只做定位：只在插槽里的会话不会被导入，按「没有文件」答复。
#[test]
fn locating_a_transcript_path_does_not_import_from_slots() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    let path = block_on(transcript.get_transcript_path(&session("legacy"))).unwrap();

    assert!(path.is_none());
    assert!(slot.translate_calls().is_empty());
    assert!(primary.created().is_empty());
}

/// 主后端上已删除的会话不再存在：删除会清掉选型登记，存在性检查不会只凭登记回答存在；
/// 同一 ID 重新创建也能正常落到后端。
#[test]
fn a_deleted_session_on_the_primary_backend_no_longer_exists() {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(InMemoryBackend::new()))
        .unwrap();
    let deleted = session("deleted");
    block_on(transcript.create_transcripts(&deleted, Path::new("/project"), None)).unwrap();
    block_on(transcript.append_entry(&deleted, user_entry("hello"), None, None)).unwrap();
    assert!(block_on(transcript.session_exists(&deleted)).unwrap());

    block_on(transcript.delete_transcript(&deleted, false)).unwrap();

    assert!(!block_on(transcript.session_exists(&deleted)).unwrap());
    block_on(transcript.create_transcripts(&deleted, Path::new("/project"), None)).unwrap();
    block_on(transcript.append_entry(&deleted, user_entry("again"), None, None)).unwrap();
    assert!(block_on(transcript.session_exists(&deleted)).unwrap());
}

/// 真实的 session 业务实现，接到同一个转录端口（主后端 + 兼容插槽）上。
fn session_harness(
    primary: &InMemoryBackend,
    slot: &FakeCompatSlot,
) -> (tempfile::TempDir, Session) {
    let dir = tempfile::tempdir().unwrap();
    let transcript = transcript_with(primary, slot);
    let pending = transcript.pending_inits();
    let service = Arc::new(TranscriptService {
        api: Box::new(transcript),
    });
    let (meta_service, _meta) = support::meta_service();
    let sink = RecordingEventSink {
        events: Arc::default(),
        fail: Arc::default(),
        bindings: Arc::default(),
    };
    let session = Session::new(
        service,
        meta_service,
        Arc::new(sink),
        support::test_config(dir.path()),
        pending,
    );
    (dir, session)
}

async fn create(core: &Session, id: &str) -> SessionId {
    core.create_session(CreateSessionParams {
        session_id: Some(session(id)),
        ..Default::default()
    })
    .await
    .unwrap()
    .context
    .session_id
}

/// 进程内登记的会话存在；只在插槽里的历史会话经存在性检查导入后也存在；两者都没有的会话不存在。
#[tokio::test]
async fn session_exists_covers_registered_imported_and_unknown_sessions() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let (_dir, core) = session_harness(&primary, &slot);
    let registered = create(&core, "registered").await;

    assert!(core.session_exists(&registered).await.unwrap());
    assert!(!core.session_exists(&session("unknown")).await.unwrap());
    assert!(slot.translate_calls().is_empty());

    assert!(core.session_exists(&session("legacy")).await.unwrap());
    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
}

/// 关闭后的会话不再登记在进程内：写过转录的仍然存在，从未落盘的不存在。
#[tokio::test]
async fn a_closed_session_exists_only_if_it_was_persisted() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    let primary = InMemoryBackend::new();
    let (_dir, core) = session_harness(&primary, &slot);
    let untouched = create(&core, "untouched").await;
    let written = create(&core, "written").await;
    core.append_message(&written, support::user_message("m", "hello"), None)
        .await
        .unwrap();
    for id in [&untouched, &written] {
        core.close_session(id, None).await.unwrap();
    }

    assert!(!core.session_exists(&untouched).await.unwrap());
    assert!(core.session_exists(&written).await.unwrap());
}

/// JSONL 后端上的真实 `Session`：同一配置根目录可以反复装配，模拟重启。
fn jsonl_session(root: &Path) -> Session {
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root),
        Duration::ZERO,
        100 * 1024 * 1024,
    ));
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(SharedJsonlStore::new(Arc::clone(&store))))
        .unwrap();
    let pending = transcript.pending_inits();
    let service = Arc::new(TranscriptService {
        api: Box::new(transcript),
    });
    let (meta_service, _meta) = support::meta_service();
    let sink = RecordingEventSink {
        events: Arc::default(),
        fail: Arc::default(),
        bindings: Arc::default(),
    };
    Session::new(
        service,
        meta_service,
        Arc::new(sink),
        support::test_config(root),
        pending,
    )
}

/// `root` 下是否有文件名含 `fragment` 的文件。
fn has_file_named(root: &Path, fragment: &str) -> bool {
    fs::read_dir(root)
        .map(|entries| {
            entries.flatten().any(|entry| {
                let path = entry.path();
                (entry.file_type().is_ok_and(|kind| kind.is_file())
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().contains(fragment)))
                    || (path.is_dir() && has_file_named(&path, fragment))
            })
        })
        .unwrap_or(false)
}

/// JSONL 后端上的真实落盘：重启后（新的 `Session` 实例、同一配置根目录）写过转录的会话仍存在，
/// 只创建过、从未写盘的会话不存在，存在性检查也不会为它建文件。
#[tokio::test]
async fn a_persisted_session_exists_after_restart_on_the_jsonl_backend() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // JSONL 后端按契约校验会话 ID，这里用合法的 UUID 形态。
    let persisted = session("00000000-0000-4000-8000-0000000000c1");
    let forgotten = session("00000000-0000-4000-8000-0000000000c2");
    {
        let first = jsonl_session(root);
        for id in [&persisted, &forgotten] {
            first
                .create_session(CreateSessionParams {
                    session_id: Some(id.clone()),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        first
            .append_message(&persisted, support::user_message("m", "hello"), None)
            .await
            .unwrap();
    }

    let restarted = jsonl_session(root);

    assert!(restarted.session_exists(&persisted).await.unwrap());
    assert!(!restarted.session_exists(&forgotten).await.unwrap());
    assert!(has_file_named(root, "0000000000c1"));
    assert!(!has_file_named(root, "0000000000c2"));
}
