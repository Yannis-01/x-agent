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
use context_management_contracts::session::{MessageBlock, MessageId, SessionScope};
use context_management_contracts::transcript::transcript::{
    ChainEntryInput, EntryInput, EntryRecord, ReadParams, StoreError, TranscriptApi,
    TranscriptError, TranscriptMessageInput, TranscriptTarget, UserEntryInput, UserMessage,
};
use context_management_contracts::transcript::{UserEntryInputExt, UserMessageExt};
use core_contracts::{SessionId, WorkspaceId};
use futures_executor::block_on;

use crate::support::{
    self, FakeCompatSlot, InMemoryBackend, RecordingEventSink, legacy_init, legacy_user,
};
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::{ListSessionsParams, ParentType, SessionApi};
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
    slot.attach_backend(primary.clone());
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
    let params = ListSessionsParams {
        limit: limit.map(|limit| limit as usize),
        ..ListSessionsParams::default()
    };
    block_on(transcript.list_transcripts(&params))
        .unwrap()
        .into_iter()
        .map(|summary| summary.session_id.as_str().to_owned())
        .collect()
}

fn listed_sub_ids(transcript: &Transcript, limit: Option<u32>) -> Vec<(String, String)> {
    let params = ListSessionsParams {
        limit: limit.map(|limit| limit as usize),
        ..ListSessionsParams::default()
    };
    block_on(transcript.list_sub_transcripts(&params, None))
        .unwrap()
        .into_iter()
        .map(|listed| {
            (
                listed.summary.session_id.as_str().to_owned(),
                listed.parent_session_id.as_str().to_owned(),
            )
        })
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

    let listed = block_on(transcript.list_transcripts(&ListSessionsParams::default())).unwrap();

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

/// 会话列表把查询条件透传给兼容插槽；分页与当前会话剔除留给会话层/传输层。
#[tokio::test]
async fn session_list_forwards_query_params_to_compat_slots() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    let primary = InMemoryBackend::new();
    let (_dir, core, _meta) = session_harness(&primary, &slot);
    let params = ListSessionsParams {
        directory: Some(PathBuf::from("/project")),
        workspace_id: Some(WorkspaceId::from("ws-a")),
        scope: Some(SessionScope::Project),
        path: Some(PathBuf::from("/project/sub")),
        roots: Some(true),
        start: Some(10),
        end: Some(20),
        search: Some("hello".to_owned()),
        limit: Some(5),
        offset: Some(2),
        include_worktrees: Some(true),
        exclude_current_session: Some(true),
        exclude_team: Some(true),
        include_archived: Some(true),
        with_sub_session: Some(true),
    };

    core.list_sessions(params).await.unwrap();

    let calls = slot.list_calls();
    let forwarded = calls.last().expect("compat slot receives the main listing");
    assert_eq!(forwarded.directory.as_deref(), Some(Path::new("/project")));
    assert_eq!(forwarded.workspace_id, Some(WorkspaceId::from("ws-a")));
    assert_eq!(forwarded.scope, Some(SessionScope::Project));
    assert_eq!(forwarded.path.as_deref(), Some(Path::new("/project/sub")));
    assert_eq!(forwarded.roots, Some(true));
    assert_eq!(forwarded.start, Some(10));
    assert_eq!(forwarded.end, Some(20));
    assert_eq!(forwarded.search.as_deref(), Some("hello"));
    assert_eq!(forwarded.include_worktrees, Some(true));
    assert_eq!(forwarded.exclude_team, Some(true));
    assert_eq!(forwarded.include_archived, Some(true));
    assert_eq!(forwarded.with_sub_session, Some(true));
    assert_eq!(forwarded.limit, None);
    assert_eq!(forwarded.offset, None);
    assert_eq!(forwarded.exclude_current_session, None);

    let sub_calls = slot.sub_list_calls();
    let sub_forwarded = sub_calls
        .last()
        .expect("compat slot receives the sub-session listing");
    assert_eq!(
        sub_forwarded.directory.as_deref(),
        Some(Path::new("/project"))
    );
    assert_eq!(sub_forwarded.scope, Some(SessionScope::Project));
    assert_eq!(sub_forwarded.limit, None);
    assert_eq!(sub_forwarded.offset, None);
}

/// 子会话列表合并主后端与兼容插槽：同一子会话以主后端为准，仅插槽持有的子会话也会出现。
#[test]
fn listing_sub_sessions_merges_compat_slots_and_primary_wins() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds_sub(
        "parent",
        "shared-child",
        5,
        vec![legacy_init("shared-child"), legacy_user("slot")],
    );
    slot.holds_sub(
        "parent",
        "slot-child",
        7,
        vec![legacy_init("slot-child"), legacy_user("slot only")],
    );
    let primary = InMemoryBackend::new();
    primary.seed(
        &session("shared-child"),
        vec![
            legacy_init("shared-child"),
            legacy_user("primary"),
            legacy_user("second"),
        ],
    );
    primary.touch(&session("shared-child"), 10);
    primary.set_parent(&session("shared-child"), &session("parent"));
    let transcript = transcript_with(&primary, &slot);

    let listed =
        block_on(transcript.list_sub_transcripts(&ListSessionsParams::default(), None)).unwrap();

    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].summary.session_id, session("shared-child"));
    assert_eq!(listed[0].parent_session_id, session("parent"));
    assert_eq!(listed[0].summary.updated_at, 10);
    assert_eq!(listed[1].summary.session_id, session("slot-child"));
    assert_eq!(listed[1].parent_session_id, session("parent"));
    assert_eq!(listed[1].summary.updated_at, 7);
}

/// 子会话列表支持按父会话过滤，只向兼容插槽取该父会话名下的子会话。
#[test]
fn listing_sub_sessions_filters_by_parent() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds_sub("parent-a", "child-a", 5, vec![legacy_user("a")]);
    slot.holds_sub("parent-b", "child-b", 7, vec![legacy_user("b")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    let listed = block_on(
        transcript.list_sub_transcripts(&ListSessionsParams::default(), Some(&session("parent-a"))),
    )
    .unwrap();

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].summary.session_id, session("child-a"));
    assert_eq!(listed[0].parent_session_id, session("parent-a"));
    let calls = slot.sub_list_calls();
    assert_eq!(calls.last().unwrap().limit, None);
}

/// 子会话的 `limit` 作用在合并去重并排序之后。
#[test]
fn listing_sub_sessions_applies_the_limit_after_merging() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds_sub(
        "parent",
        "slot-child",
        20,
        vec![legacy_init("slot-child"), legacy_user("slot only")],
    );
    let primary = InMemoryBackend::new();
    primary.seed(
        &session("primary-child"),
        vec![legacy_init("primary-child"), legacy_user("primary")],
    );
    primary.touch(&session("primary-child"), 10);
    primary.set_parent(&session("primary-child"), &session("parent"));
    let transcript = transcript_with(&primary, &slot);

    assert_eq!(
        listed_sub_ids(&transcript, Some(1)),
        [("slot-child".to_owned(), "parent".to_owned())]
    );
}

/// 主后端没有的会话，第一次读取就由插槽翻译并导入主后端，读到的就是导入后的记录。
#[test]
fn reading_a_session_only_a_compat_slot_holds_loads_it_from_the_primary_backend() {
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

/// 翻译失败时原样报错且不留下选型；故障排除后再次访问重新翻译并成功加载。
#[test]
fn a_failed_translation_is_reported_and_can_be_retried() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("a"), legacy_user("b")],
    );
    slot.fails_translation();
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::IoError { .. })
    ));
    assert!(primary.created().is_empty());
    assert_eq!(slot.translate_calls().len(), 1);

    slot.recovers_translation();
    let records = read(&transcript, "legacy").unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(primary.entries(&session("legacy")).len(), 3);
    assert_eq!(slot.translate_calls().len(), 2);
}

/// 翻译返回成功但没有生成会话视为插槽故障：报错且不登记选型，恢复后重新翻译可加载。
#[test]
fn a_slot_that_reports_success_without_producing_a_transcript_is_rejected() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    slot.produces_no_transcript();
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::BackendError { .. })
    ));
    assert!(primary.created().is_empty());
    assert_eq!(slot.translate_calls().len(), 1);

    slot.recovers_translation();
    assert_eq!(read(&transcript, "legacy").unwrap().len(), 2);
    assert_eq!(slot.translate_calls().len(), 2);
}

/// 多个插槽都能承接时，按注册顺序取第一个。
#[test]
fn the_first_registered_compatible_slot_translates_the_session() {
    let first = FakeCompatSlot::new("legacy-a");
    let second = FakeCompatSlot::new("legacy-b");
    first.holds("legacy", 5, vec![legacy_user("from a")]);
    second.holds("legacy", 5, vec![legacy_user("from b")]);
    let primary = InMemoryBackend::new();
    first.attach_backend(primary.clone());
    second.attach_backend(primary.clone());
    let transcript = Transcript::new();
    transcript.register_store(Box::new(primary)).unwrap();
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
    slot.holds_sub(
        "legacy",
        "child",
        5,
        vec![legacy_init("child"), legacy_user("child hello")],
    );
    let transcript = transcript_with(&InMemoryBackend::new(), &slot);
    block_on(transcript.delete_transcript(&session("deleted"), false)).unwrap();

    let ids = block_on(transcript.list_session_ids()).unwrap();

    assert_eq!(ids, [session("child"), session("legacy")]);
    assert_eq!(listed_ids(&transcript, None), ["legacy"]);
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

/// 翻译失败原样报错，不以「不存在」掩盖故障；故障排除后再次检查完成翻译并存在。
#[test]
fn a_failed_translation_is_reported_instead_of_answering_no() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("a"), legacy_user("b")],
    );
    slot.fails_translation();
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    assert!(matches!(
        block_on(transcript.session_exists(&session("legacy"))),
        Err(TranscriptError::IoError { .. })
    ));
    assert!(primary.created().is_empty());

    slot.recovers_translation();
    assert!(block_on(transcript.session_exists(&session("legacy"))).unwrap());
    assert_eq!(primary.entries(&session("legacy")).len(), 3);
}

/// 定位转录文件前先做存在性检查：只在插槽里的会话会先完成翻译导入，再按主后端定位。
#[test]
fn locating_a_transcript_path_imports_from_slots_first() {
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
    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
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
) -> (tempfile::TempDir, Session, support::FakeMetaApi) {
    let dir = tempfile::tempdir().unwrap();
    let transcript = transcript_with(primary, slot);
    let pending = transcript.pending_inits();
    let service = Arc::new(TranscriptService {
        api: Box::new(transcript),
    });
    let (meta_service, meta) = support::meta_service();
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
    (dir, session, meta)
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
    let (_dir, core, _meta) = session_harness(&primary, &slot);
    let registered = create(&core, "registered").await;

    assert!(core.session_exists(&registered).await.unwrap());
    assert!(!core.session_exists(&session("unknown")).await.unwrap());
    assert!(slot.translate_calls().is_empty());

    assert!(core.session_exists(&session("legacy")).await.unwrap());
    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
}

/// 首次与并发查询兼容插槽会话都存在性检查里等待翻译完成，不返回假的不存在。
#[tokio::test]
async fn session_exists_waits_for_compat_translation_and_never_answers_false_early() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    slot.delays_translation(Duration::from_millis(50));
    let primary = InMemoryBackend::new();
    let (_dir, core, _meta) = session_harness(&primary, &slot);
    let legacy = session("legacy");

    let (first, second) = tokio::join!(core.session_exists(&legacy), core.session_exists(&legacy));

    assert!(first.unwrap());
    assert!(second.unwrap());
    assert_eq!(slot.translate_calls().len(), 1);
    assert_eq!(primary.entries(&legacy).len(), 2);
}

/// 其他会话操作先做存在性检查：兼容会话完成翻译并恢复登记后再执行操作。
#[tokio::test]
async fn session_operations_open_a_compat_session_after_translation() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let primary = InMemoryBackend::new();
    let (_dir, core, _meta) = session_harness(&primary, &slot);

    core.append_message(
        &session("legacy"),
        support::user_message("m2", "second"),
        None,
    )
    .await
    .unwrap();

    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert!(core.get_cwd(&session("legacy")).is_ok());
    assert_eq!(
        core.get_session_messages(&session("legacy"), None)
            .unwrap()
            .messages
            .len(),
        2
    );
}

/// 关闭后的会话不再登记在进程内：写过转录的仍然存在，从未落盘的不存在。
#[tokio::test]
async fn a_closed_session_exists_only_if_it_was_persisted() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    let primary = InMemoryBackend::new();
    let (_dir, core, _meta) = session_harness(&primary, &slot);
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

/// 会话层打开 `withSubSession` 时能看到只在兼容插槽里的子会话，并带父会话与形态。
#[tokio::test]
async fn listing_sessions_with_sub_sessions_includes_compat_children() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "parent",
        100,
        vec![legacy_init("parent"), legacy_user("parent hello")],
    );
    slot.holds_sub(
        "parent",
        "child",
        200,
        vec![legacy_init("child"), legacy_user("child hello")],
    );
    let primary = InMemoryBackend::new();
    let (_dir, core, meta) = session_harness(&primary, &slot);
    meta.insert(
        &session("parent"),
        "first_prompt",
        serde_json::json!("parent hello"),
    );
    meta.insert(
        &session("child"),
        "first_prompt",
        serde_json::json!("child hello"),
    );

    let responses = core
        .list_sessions(ListSessionsParams {
            with_sub_session: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    let ids: Vec<&str> = responses
        .iter()
        .map(|response| response.info.id.as_str())
        .collect();
    assert_eq!(ids, ["child", "parent"]);
    let child = responses
        .iter()
        .find(|response| response.info.id == session("child"))
        .unwrap();
    assert_eq!(child.info.parent_id.as_ref(), Some(&session("parent")));
    assert_eq!(child.info.parent_type, Some(ParentType::Parent));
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

/// 真实 JSONL 主后端遇到旧格式文件（`xxx.jsonl` 与旧 `xxx/subagents/agent-*.jsonl`）时不认领，
/// 访问 `xxx` 由兼容插槽翻译导入并生成主后端的 v2 主转录。
#[tokio::test]
async fn legacy_jsonl_files_are_imported_from_the_compat_slot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let project = root.join("projects").join("-project");
    let session_dir = project.join("legacy");
    fs::create_dir_all(session_dir.join("subagents")).unwrap();
    fs::write(project.join("legacy.jsonl"), b"{\"type\":\"user\"}\n").unwrap();
    fs::write(
        session_dir.join("subagents").join("agent-a1b2-.jsonl"),
        b"{\"type\":\"user\"}\n",
    )
    .unwrap();
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root),
        Duration::ZERO,
        100 * 1024 * 1024,
    ));
    slot.attach_backend(SharedJsonlStore::new(Arc::clone(&store)));
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(SharedJsonlStore::new(store)))
        .unwrap();
    transcript
        .register_compat_store(Box::new(slot.clone()))
        .unwrap();

    let records = transcript
        .read_events(
            &TranscriptTarget::Session(session("legacy")),
            &ReadParams::default(),
        )
        .await
        .unwrap();

    assert_eq!(records.len(), 2);
    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert!(project.join("legacy.v2.jsonl").is_file());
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
