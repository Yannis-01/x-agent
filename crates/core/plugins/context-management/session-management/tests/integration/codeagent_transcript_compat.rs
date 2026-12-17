//! 兼容插槽：每个会话级接口执行前先看主后端是否持有该会话，没有就由插槽翻译并导入主后端，
//! 之后一切经主后端完成；列表以主后端为准合并插槽的列表；转换不改动插槽里的旧数据。

use std::collections::HashMap;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;

use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use context_management_contracts::transcript::transcript::{
    ChainEntryInput, EntryInput, EntryRecord, EntryValue, ReadParams, StoreError, TranscriptApi,
    TranscriptCompatibleBackend, TranscriptError, TranscriptMessageInput, TranscriptSummary,
    TranscriptTarget, TranslatedTranscript, UserEntryInput, UserMessage,
};
use context_management_contracts::transcript::{UserEntryInputExt, UserMessageExt};
use context_management_contracts::{BoxFuture, session::MessageBlock, session::MessageId};
use core_contracts::SessionId;
use futures_executor::block_on;
use serde_json::json;

use crate::support::InMemoryBackend;

const LEGACY_KIND: &str = "legacy-jsonl";

/// 插槽持有的一个旧会话：列表用的摘要与翻译结果。
struct Held {
    summary: TranscriptSummary,
    entries: Vec<EntryValue>,
}

#[derive(Default)]
struct SlotState {
    kind: &'static str,
    fingerprint: Option<String>,
    sessions: Mutex<HashMap<SessionId, Held>>,
    translate_calls: Mutex<Vec<SessionId>>,
}

/// 假兼容插槽：按会话登记翻译结果并记录翻译调用；克隆共享同一份状态。
#[derive(Clone, Default)]
struct FakeCompatSlot {
    state: Arc<SlotState>,
}
impl FakeCompatSlot {
    fn new(kind: &'static str) -> Self {
        Self::with_fingerprint(kind, None)
    }

    /// 带配置指纹的插槽，用来验证同类重复注册的判定。
    fn with_fingerprint(kind: &'static str, fingerprint: Option<&str>) -> Self {
        Self {
            state: Arc::new(SlotState {
                kind,
                fingerprint: fingerprint.map(str::to_owned),
                ..SlotState::default()
            }),
        }
    }

    /// 登记一个旧会话：`updated_at` 进入列表摘要，`entries` 是翻译结果。
    fn holds(&self, id: &str, updated_at: u64, entries: Vec<EntryValue>) {
        self.state.sessions.lock().unwrap().insert(
            session(id),
            Held {
                summary: summary(id, entries.len() as u64, updated_at),
                entries,
            },
        );
    }

    fn translate_calls(&self) -> Vec<SessionId> {
        self.state.translate_calls.lock().unwrap().clone()
    }

    /// 插槽里仍保留的该会话旧数据。
    fn held_entries(&self, id: &str) -> Vec<EntryValue> {
        self.state
            .sessions
            .lock()
            .unwrap()
            .get(&session(id))
            .map(|held| held.entries.clone())
            .unwrap_or_default()
    }
}

impl TranscriptCompatibleBackend for FakeCompatSlot {
    fn kind(&self) -> &'static str {
        self.state.kind
    }

    fn config_fingerprint(&self) -> Option<String> {
        self.state.fingerprint.clone()
    }

    fn list_transcript(
        &self,
        _limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        let listed = self
            .state
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|held| held.summary.clone())
            .collect();
        Box::pin(ready(Ok(listed)))
    }

    fn is_compatible(&self, session_id: &SessionId) -> BoxFuture<'_, bool> {
        let held = self.state.sessions.lock().unwrap().contains_key(session_id);
        Box::pin(ready(held))
    }

    fn transcript_translate(
        &self,
        session_id: &SessionId,
    ) -> BoxFuture<'_, Result<TranslatedTranscript, TranscriptError>> {
        self.state
            .translate_calls
            .lock()
            .unwrap()
            .push(session_id.clone());
        let state = &self.state;
        let result = state
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|held| TranslatedTranscript {
                working_directory: PathBuf::from("/project"),
                parent_session_id: None,
                entries: held.entries.clone(),
            })
            .ok_or_else(|| unavailable(session_id));
        Box::pin(ready(result))
    }
}

fn session(id: &str) -> SessionId {
    SessionId::from(id)
}

fn summary(id: &str, message_count: u64, updated_at: u64) -> TranscriptSummary {
    TranscriptSummary {
        session_id: session(id),
        file_size: 0,
        message_count,
        first_prompt: None,
        created_at: updated_at,
        updated_at,
    }
}

fn unavailable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendUnavailable {
        session_id: session_id.as_str().to_owned(),
    }
}

/// 旧存储里的一条用户消息。
fn user(text: &str) -> EntryValue {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

/// 旧存储里的会话 init 条目。
fn init(id: &str) -> EntryValue {
    json!({"type": "system", "subtype": "init", "message": {"sessionId": id, "cwd": "/project"}})
}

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
    slot.holds("shared", 99, vec![user("legacy copy")]);
    slot.holds("legacy-only", 5, vec![user("legacy only")]);
    let primary = InMemoryBackend::new();
    primary.seed(&session("shared"), vec![user("primary copy")]);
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
    slot.holds("b", 5, vec![user("b")]);
    slot.holds("c", 1, vec![user("c")]);
    let primary = InMemoryBackend::new();
    primary.seed(&session("a"), vec![user("a")]);
    primary.touch(&session("a"), 10);
    let transcript = transcript_with(&primary, &slot);

    assert_eq!(listed_ids(&transcript, Some(2)), ["a", "b"]);
}

/// 主后端没有的会话，第一次读取就由插槽翻译并导入主后端，读到的就是导入后的记录。
#[test]
fn reading_a_session_only_a_compat_slot_holds_imports_it_into_the_primary_backend() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![init("legacy"), user("hello")]);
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
    slot.holds("legacy", 5, vec![init("legacy"), user("hello")]);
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
    slot.holds("legacy", 5, vec![init("legacy"), user("a"), user("b")]);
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
    first.holds("legacy", 5, vec![user("from a")]);
    second.holds("legacy", 5, vec![user("from b")]);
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
    slot.holds("legacy", 5, vec![user("hello")]);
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
    first.holds("legacy", 5, vec![user("from first")]);
    let transcript = transcript_with(&InMemoryBackend::new(), &first);
    let again = FakeCompatSlot::with_fingerprint(LEGACY_KIND, Some("config-a"));
    again.holds("legacy", 5, vec![user("from again")]);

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
    slot.holds("legacy", 5, vec![init("legacy"), user("hello")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    block_on(transcript.flush(&session("legacy"))).unwrap();
    block_on(transcript.relocate_transcript(&session("legacy"), Path::new("/moved"))).unwrap();

    assert_eq!(slot.translate_calls(), vec![session("legacy")]);
    assert_eq!(primary.entries(&session("legacy")).len(), 2);
}

/// 删除只在插槽里存在的会话不触发导入：插槽的旧数据原样保留，会话记为已删除后不再出现在列表里，
/// 也不会被再次导入。
#[test]
fn deleting_a_session_only_a_slot_holds_hides_it_without_importing() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![user("hello")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);

    let report = block_on(transcript.delete_transcript(&session("legacy"), false)).unwrap();

    assert_eq!(report.file_removed, Some(false));
    assert!(slot.translate_calls().is_empty());
    assert!(primary.created().is_empty());
    assert_eq!(slot.held_entries("legacy"), vec![user("hello")]);
    assert!(listed_ids(&transcript, None).is_empty());
    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}

/// 删除已导入的会话只删主后端上的转录：插槽的旧数据保留，会话不再出现在列表里，也不会被再次导入。
#[test]
fn deleting_an_imported_session_hides_it_and_it_is_not_imported_again() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![init("legacy"), user("hello")]);
    let primary = InMemoryBackend::new();
    let transcript = transcript_with(&primary, &slot);
    read(&transcript, "legacy").unwrap();

    let report = block_on(transcript.delete_transcript(&session("legacy"), true)).unwrap();

    assert_eq!(report.file_removed, Some(true));
    assert!(primary.entries(&session("legacy")).is_empty());
    assert_eq!(slot.held_entries("legacy").len(), 2);
    assert!(listed_ids(&transcript, None).is_empty());
    assert!(matches!(
        read(&transcript, "legacy"),
        Err(TranscriptError::BackendUnavailable { .. })
    ));
    assert_eq!(slot.translate_calls().len(), 1);
}

/// `list_session_ids` 同时汇总插槽持有的会话，已删除的不再出现（内存主后端不枚举会话 ID）。
#[test]
fn listing_session_ids_includes_sessions_held_by_slots() {
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds("legacy", 5, vec![user("hello")]);
    slot.holds("deleted", 5, vec![user("gone")]);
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
    slot.holds("legacy", 5, vec![init("legacy"), user("a"), user("b")]);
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
