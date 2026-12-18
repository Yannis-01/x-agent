//! JSONL 后端 `transcript_path` 的单元测试：只读定位，不采纳、不修复、不建文件。
//!
//! 用真实 `JsonlStore` + 临时 `config_home`：定位要扫盘上的既有文件，替不掉。工作目录用固定路径
//! （`/w/a`、`/w/b`），它只被净化成项目目录名，不需要真实存在。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use context_management_contracts::transcript::transcript::{
    TranscriptError, TranscriptStoreBackend,
};
use core_contracts::SessionId;
use serde_json::json;

use super::JsonlStore;
use crate::codeagent::transcript_jsonl::{JsonlStoreConfig, TRANSCRIPT_SUFFIX};

// ---- 辅助 ----

fn store(home: &Path) -> JsonlStore {
    JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::ZERO,
        100_usize * 1024_usize * 1024_usize,
    )
}

fn session() -> SessionId {
    SessionId::from(uuid::Uuid::new_v4().to_string())
}

fn working_dir() -> &'static Path {
    Path::new("/w/a")
}

/// 镜像布局契约：`{home}/projects/{sanitize(cwd)}/{sid}.v2.jsonl`。
fn session_file(home: &Path, working_directory: &Path, session_id: &SessionId) -> PathBuf {
    home.join("projects")
        .join(working_directory.to_string_lossy().replace('/', "-"))
        .join(format!("{session_id}{TRANSCRIPT_SUFFIX}"))
}

/// 一条最小可写的用户消息条目。
fn message_entry(text: &str) -> serde_json::Value {
    json!({
        "type": "user",
        "cwd": ".",
        "message": { "role": "user", "content": text },
    })
}

/// 写一个空文件（含父目录）。
fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
}

async fn locate(
    store: &JsonlStore,
    session_id: &SessionId,
    working_directory: Option<&Path>,
    parent: Option<&SessionId>,
) -> Result<Option<PathBuf>, TranscriptError> {
    store
        .transcript_path(session_id, working_directory, parent)
        .await
}

// ---- 用例 ----

/// 盘上没有、也没给工作目录：没有文件可回答。
#[tokio::test]
async fn unknown_session_without_a_working_directory_has_no_path() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());

    assert_eq!(locate(&store, &session(), None, None).await.unwrap(), None);
}

/// 给出工作目录时按 `create_transcripts` 的落点规则推导将要落盘的路径；文件不会被创建，
/// 会话也不会因此被登记。
#[tokio::test]
async fn derives_the_future_path_from_the_working_directory_without_creating_it() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();

    let path = locate(&store, &session, Some(working_dir()), None)
        .await
        .unwrap()
        .expect("a working directory yields a derived path");

    assert_eq!(path, session_file(home.path(), working_dir(), &session));
    assert!(path.is_absolute(), "the layout is rooted at config_home");
    assert!(!path.exists(), "locating must not create the file");
    assert!(
        store.registered(&session).is_none(),
        "locating must not adopt"
    );
}

/// 子代理形态：给出父会话时落点折叠进父会话目录的 `subagents/`。
#[tokio::test]
async fn derives_a_subagent_form_path_under_the_parent_session_directory() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let parent = session();
    let child = session();
    store
        .create_transcripts(&parent, working_dir(), None)
        .await
        .unwrap();

    let path = locate(&store, &child, Some(working_dir()), Some(&parent))
        .await
        .unwrap()
        .expect("a working directory yields a derived path");

    let expected = session_file(home.path(), working_dir(), &parent)
        .parent()
        .unwrap()
        .join(parent.as_str())
        .join("subagents")
        .join(format!("agent-{child}{TRANSCRIPT_SUFFIX}"));
    assert_eq!(path, expected);
    assert!(!path.exists());
}

/// 已登记的会话回答登记的路径：与写入落到的文件一致，且登记优先于按工作目录的推导。
#[tokio::test]
async fn registered_sessions_answer_the_registered_file() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store
        .append_entry(&session, message_entry("hi"), None, None)
        .await
        .unwrap();

    let path = locate(&store, &session, None, None).await.unwrap().unwrap();

    assert_eq!(path, session_file(home.path(), working_dir(), &session));
    assert!(path.is_file());
    let other_cwd = Path::new("/w/b");
    assert_eq!(
        locate(&store, &session, Some(other_cwd), None)
            .await
            .unwrap(),
        Some(path)
    );
}

/// 未登记但盘上已有的转录：全局扫描到就回答它的位置，不登记、不修复。
#[tokio::test]
async fn finds_an_existing_file_on_disk_without_registering_or_repairing() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    let file = session_file(home.path(), working_dir(), &session);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "not a transcript line without newline").unwrap();

    assert_eq!(
        locate(&store, &session, None, None).await.unwrap(),
        Some(file.clone())
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "not a transcript line without newline",
        "locating must not repair the file"
    );
    assert!(store.registered(&session).is_none());
}

/// R36：同一个会话换了工作目录的拼写时，别的项目目录里的既有转录优先于推导路径。
#[tokio::test]
async fn reuses_an_existing_transcript_from_another_project_directory() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    let existing = session_file(home.path(), Path::new("/w/old"), &session);
    touch(&existing);

    assert_eq!(
        locate(&store, &session, Some(working_dir()), None)
            .await
            .unwrap(),
        Some(existing)
    );
}

/// 关闭持久化时后端不建文件：不能推导将来也不会出现的路径，但盘上已有的旧转录仍可定位。
#[tokio::test]
async fn persistence_disabled_only_locates_files_already_on_disk() {
    let home = tempfile::tempdir().unwrap();
    let mut config = JsonlStoreConfig::new(home.path());
    config.persistence_enabled = false;
    let store = JsonlStore::with_test_write_settings(
        config,
        Duration::ZERO,
        100_usize * 1024_usize * 1024_usize,
    );
    let session = session();

    assert_eq!(
        locate(&store, &session, Some(working_dir()), None)
            .await
            .unwrap(),
        None
    );

    let file = session_file(home.path(), working_dir(), &session);
    touch(&file);
    assert_eq!(
        locate(&store, &session, None, None).await.unwrap(),
        Some(file)
    );
}

/// 已删除的会话没有转录可定位；非法 ID 在扫描之前就被拒绝。
#[tokio::test]
async fn deleted_or_invalid_sessions_have_no_path() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, working_dir(), None)
        .await
        .unwrap();
    store.delete_transcript(&session, true).await.unwrap();
    assert_eq!(locate(&store, &session, None, None).await.unwrap(), None);

    let invalid = SessionId::from("../escape");
    assert!(
        locate(&store, &invalid, Some(working_dir()), None)
            .await
            .is_err()
    );
}
