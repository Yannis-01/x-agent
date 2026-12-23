//! 兼容插槽的旧数据交接：导入成功后，插槽把旧会话文件搬进主后端的会话数据目录，之后随 `cd`
//! 的会话目录迁移一起搬走、随会话删除一起清理；不搬运或搬运失败的插槽保持列表合并与删除隐藏。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use context_management_contracts::session::ListSessionsParams;
use context_management_contracts::transcript::transcript::{
    EntryRecord, ReadParams, TranscriptApi, TranscriptError, TranscriptTarget,
};
use core_contracts::SessionId;
use futures_executor::block_on;

use crate::support::{FakeCompatSlot, InMemoryBackend, LEGACY_FILE, legacy_init, legacy_user};

const LEGACY_KIND: &str = "legacy-jsonl";

fn session(id: &str) -> SessionId {
    SessionId::from(id)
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

fn read(transcript: &Transcript, id: &str) -> Vec<EntryRecord> {
    block_on(transcript.read_events(
        &TranscriptTarget::Session(session(id)),
        &ReadParams::default(),
    ))
    .unwrap()
}

fn listed_ids(transcript: &Transcript) -> Vec<String> {
    block_on(transcript.list_transcripts(&ListSessionsParams::default()))
        .unwrap()
        .into_iter()
        .map(|summary| summary.session_id.as_str().to_owned())
        .collect()
}

/// JSONL 后端上的转录端口：主后端能给出转录文件的位置，导入后会交接旧数据。
fn jsonl_transcript(root: &Path, slot: &FakeCompatSlot) -> Transcript {
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root),
        Duration::ZERO,
        100 * 1024 * 1024,
    ));
    let shared = SharedJsonlStore::new(Arc::clone(&store));
    slot.attach_backend(shared.clone());
    let transcript = Transcript::new();
    transcript.register_store(Box::new(shared)).unwrap();
    transcript
        .register_compat_store(Box::new(slot.clone()))
        .unwrap();
    transcript
}

/// 异步上下文里读取会话主转录（JSONL 后端需要在 tokio 运行时内驱动，不能用 `block_on`）。
async fn read_async(transcript: &Transcript, session_id: &SessionId) -> Vec<EntryRecord> {
    transcript
        .read_events(
            &TranscriptTarget::Session(session_id.clone()),
            &ReadParams::default(),
        )
        .await
        .unwrap()
}

/// 翻译调用收到主后端提供的会话数据根目录与 Core 运行环境。
#[tokio::test]
async fn translation_receives_session_data_dir_and_environment() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = session("00000000-0000-4000-8000-0000000000e2");
    let slot = FakeCompatSlot::new(LEGACY_KIND);
    slot.holds(
        legacy.as_str(),
        5,
        vec![legacy_init(legacy.as_str()), legacy_user("hello")],
    );
    let transcript = jsonl_transcript(dir.path(), &slot);

    read_async(&transcript, &legacy).await;

    let requests = slot.translate_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].session_id, legacy);
    assert_eq!(requests[0].session_data_dir, dir.path().join("projects"));
    assert_eq!(requests[0].environment.config_home, dir.path());
    assert_eq!(
        requests[0].environment.app_version,
        codeagent_plugin_session_management::codeagent::session::ids::APP_VERSION
    );
    assert_eq!(
        requests[0].environment.platform,
        std::env::consts::OS.to_owned()
    );
}

/// `root` 下名为 `file_name` 的文件；找不到为 `None`。
fn find_file(root: &Path, file_name: &str) -> Option<PathBuf> {
    fs::read_dir(root).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return find_file(&path, file_name);
        }
        (path.file_name().is_some_and(|name| name == file_name)).then_some(path)
    })
}

/// 导入成功后把旧数据交接进会话数据目录下的 `compat` 子目录：插槽不再持有该会话，列表只来自
/// 主后端，删除时旧数据随会话目录一起清理，不存在「已删除」标记，也不会被再次导入。
#[tokio::test]
async fn legacy_files_are_handed_over_into_the_session_data_dir_after_import() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = session("00000000-0000-4000-8000-0000000000e1");
    let slot = FakeCompatSlot::new(LEGACY_KIND).moves_legacy();
    slot.holds(
        legacy.as_str(),
        5,
        vec![legacy_init(legacy.as_str()), legacy_user("hello")],
    );
    let transcript = jsonl_transcript(dir.path(), &slot);
    assert!(slot.handover_calls().is_empty());

    read_async(&transcript, &legacy).await;

    let calls = slot.handover_calls();
    assert_eq!(calls.len(), 1);
    let directory = &calls[0].1;
    assert!(directory.ends_with(Path::new(legacy.as_str()).join("compat")));
    assert!(directory.join(LEGACY_FILE).is_file(), "{directory:?}");
    assert!(slot.held_entries(legacy.as_str()).is_empty());
    assert_eq!(listed_ids(&transcript), [legacy.as_str()]);

    transcript.delete_transcript(&legacy, true).await.unwrap();

    assert!(!transcript.session_exists(&legacy).await.unwrap());
    assert!(find_file(dir.path(), LEGACY_FILE).is_none());
    assert_eq!(slot.translate_calls().len(), 1);
}

/// 主后端定位不到转录文件（内存后端）时没有交接目录：不调用交接，会话仍由插槽持有，列表照常合并。
#[test]
fn handover_is_skipped_when_the_backend_locates_no_transcript_file() {
    let slot = FakeCompatSlot::new(LEGACY_KIND).moves_legacy();
    slot.holds(
        "legacy",
        5,
        vec![legacy_init("legacy"), legacy_user("hello")],
    );
    let transcript = transcript_with(&InMemoryBackend::new(), &slot);

    read(&transcript, "legacy");

    assert!(slot.handover_calls().is_empty());
    assert_eq!(slot.held_entries("legacy").len(), 2);
    assert_eq!(listed_ids(&transcript), ["legacy"]);
}

/// 交接失败不影响导入：转录已在主后端上，会话按仍被插槽持有处理（插槽不清除旧数据时删除报错）。
#[tokio::test]
async fn a_failed_handover_keeps_the_import_and_the_slot_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = session("00000000-0000-4000-8000-0000000000e1");
    let slot = FakeCompatSlot::new(LEGACY_KIND).fails_handover();
    slot.holds(
        legacy.as_str(),
        5,
        vec![legacy_init(legacy.as_str()), legacy_user("hello")],
    );
    let transcript = jsonl_transcript(dir.path(), &slot);

    assert_eq!(read_async(&transcript, &legacy).await.len(), 2);

    assert_eq!(slot.handover_calls().len(), 1);
    assert_eq!(slot.held_entries(legacy.as_str()).len(), 2);
    let error = transcript
        .delete_transcript(&legacy, true)
        .await
        .unwrap_err();

    assert!(matches!(error, TranscriptError::BackendError { .. }));
    assert_eq!(read_async(&transcript, &legacy).await.len(), 2);
    assert_eq!(listed_ids(&transcript), [legacy.as_str()]);
}

/// 交接后的旧文件随会话目录一起迁移：`cd` 把转录搬到新项目目录时，旧文件跟过去，原位置不再保留。
#[tokio::test]
async fn legacy_files_move_with_the_session_directory_on_relocate() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = session("00000000-0000-4000-8000-0000000000e1");
    let slot = FakeCompatSlot::new(LEGACY_KIND).moves_legacy();
    slot.holds(
        legacy.as_str(),
        5,
        vec![legacy_init(legacy.as_str()), legacy_user("hello")],
    );
    let transcript = jsonl_transcript(dir.path(), &slot);
    read_async(&transcript, &legacy).await;
    let before = find_file(dir.path(), LEGACY_FILE).unwrap();

    transcript
        .relocate_transcript(&legacy, Path::new("/elsewhere"))
        .await
        .unwrap();

    let after = find_file(dir.path(), LEGACY_FILE).unwrap();
    assert_ne!(before, after);
    assert!(after.ends_with(Path::new(legacy.as_str()).join("compat").join(LEGACY_FILE)));
    assert!(!before.exists());
}
