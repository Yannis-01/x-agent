//! JSONL 后端 `relocate_transcript`（`cd` 的转录迁移）的单元测试。
//!
//! 用真实 `JsonlStore` + 临时 `config_home`：迁移要打盘，替不掉。工作目录用固定路径
//! （`/w/a`、`/w/b`），它只被净化成项目目录名，不需要真实存在。
//!
//! 删除事务（`store/delete.rs`）同样直接打盘，一并在本文件里覆盖：没有主转录文件时也要清掉
//! 会话数据目录。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use context_management_contracts::transcript::transcript::{
    EntryValue, ReadParams, TranscriptError, TranscriptStoreBackend, TranscriptTarget,
};
use core_contracts::SessionId;
use serde_json::json;

use super::{JsonlStore, JsonlStoreConfig};

// ---- 辅助 ----

/// `config_home` 与工作目录都恒定，用例只需断言相对位置。
fn store(home: &Path) -> JsonlStore {
    JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::ZERO,
        100 * 1024 * 1024,
    )
}

fn session() -> SessionId {
    SessionId::from(uuid::Uuid::new_v4().to_string())
}

/// 迁移前的工作目录。
fn from_directory() -> &'static Path {
    Path::new("/w/a")
}

/// 迁移后的工作目录。
fn to_directory() -> &'static Path {
    Path::new("/w/b")
}

/// 镜像布局契约：`{home}/projects/{sanitize(cwd)}`。
fn project_dir(home: &Path, working_directory: &Path) -> PathBuf {
    let sanitized: String = working_directory
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect();
    home.join("projects").join(sanitized)
}

fn session_file(home: &Path, working_directory: &Path, session_id: &SessionId) -> PathBuf {
    project_dir(home, working_directory).join(format!("{session_id}.v2.jsonl"))
}

fn session_dir(home: &Path, working_directory: &Path, session_id: &SessionId) -> PathBuf {
    project_dir(home, working_directory).join(session_id.as_str())
}

/// 一条最小可写的用户消息条目：`uuid` / `timestamp` / 链字段由后端补全。
fn message_entry(text: &str) -> EntryValue {
    json!({
        "type": "user",
        "cwd": ".",
        "message": { "role": "user", "content": text },
    })
}

/// 子代理（旁链）条目：带 agentId 才会落到会话目录下的子代理文件。
fn sidechain_entry(agent_id: &str, text: &str) -> EntryValue {
    json!({
        "type": "user",
        "isSidechain": true,
        "agentId": agent_id,
        "cwd": ".",
        "message": { "role": "user", "content": text },
    })
}

/// 文件里的条目行数：每一行都是一条条目，没有单独占行的格式头。
fn file_lines(path: &Path) -> usize {
    let text = String::from_utf8(fs::read(path).unwrap()).unwrap();
    text.lines().count()
}

// ---- 用例 ----

/// 迁移把主文件与会话目录（子代理转录）一起搬到新项目目录，后续读写走新位置。
#[tokio::test]
async fn relocation_moves_the_transcript_and_following_writes_use_the_new_directory() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, from_directory(), None)
        .await
        .unwrap();
    store
        .append_entry(&session, message_entry("first"), None, None)
        .await
        .unwrap();
    store
        .append_entry(&session, sidechain_entry("a1", "child"), None, None)
        .await
        .unwrap();

    let old_file = session_file(home.path(), from_directory(), &session);
    let new_file = session_file(home.path(), to_directory(), &session);
    let old_agent = session_dir(home.path(), from_directory(), &session)
        .join("subagents")
        .join("agent-a1.v2.jsonl");
    let new_agent = session_dir(home.path(), to_directory(), &session)
        .join("subagents")
        .join("agent-a1.v2.jsonl");
    assert!(old_file.is_file(), "迁移前主文件在旧项目目录");
    assert!(old_agent.is_file(), "迁移前子代理转录在旧会话目录");

    store
        .relocate_transcript(&session, to_directory())
        .await
        .unwrap();

    assert!(!old_file.exists(), "迁移后旧主文件不应残留");
    assert!(
        !session_dir(home.path(), from_directory(), &session).exists(),
        "迁移后旧会话目录不应残留"
    );
    assert!(new_file.is_file(), "主文件应落在新项目目录");
    assert!(new_agent.is_file(), "子代理转录应随会话目录一起搬走");
    // 格式版本随第一条条目一起搬走：新位置的文件仍由它声明格式版本。
    let first_line = String::from_utf8(fs::read(&new_file).unwrap())
        .unwrap()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(
        first_line.contains("\"format\":2"),
        "迁移后新位置的文件应保留格式版本：{first_line}"
    );

    // 读走新位置：主转录与子代理转录的历史条目都还在。
    let records = store
        .read_events(
            &TranscriptTarget::Session(session.clone()),
            &ReadParams::default(),
        )
        .await
        .unwrap();
    assert_eq!(records.len(), 1, "主转录迁移不得丢条目");
    let agent_records = store
        .read_events(
            &TranscriptTarget::Agent {
                session_id: session.clone(),
                agent_id: "a1".to_string(),
                explicit_path: None,
            },
            &ReadParams::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        agent_records.len(),
        1,
        "子代理转录应随会话目录搬到新位置且可读"
    );

    // 写走新位置：新条目追加到新项目目录的文件里。
    store
        .append_entry(&session, message_entry("second"), None, None)
        .await
        .unwrap();
    store.flush(&session).await.unwrap();
    assert_eq!(file_lines(&new_file), 2, "新写入应落到新位置的同一个文件");
    assert!(!old_file.exists(), "迁移后不得在旧位置重建文件");

    // 子代理写入同样走新目录。
    store
        .append_entry(&session, sidechain_entry("a1", "child-2"), None, None)
        .await
        .unwrap();
    store.flush(&session).await.unwrap();
    assert_eq!(file_lines(&new_agent), 2);
}

#[tokio::test]
async fn forget_session_releases_in_memory_session_state_and_allows_rewrite() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, from_directory(), None)
        .await
        .unwrap();
    store
        .append_entry(&session, message_entry("first"), None, None)
        .await
        .unwrap();
    assert!(store.sessions.lock().unwrap().contains_key(&session));
    assert!(store.path_cache.lock().unwrap().contains_key(&session));

    store.forget_session(&session).await;

    assert!(!store.sessions.lock().unwrap().contains_key(&session));
    assert!(!store.path_cache.lock().unwrap().contains_key(&session));
    assert!(!store.relocate_locks.lock().unwrap().contains_key(&session));

    store
        .append_entry(&session, message_entry("second"), None, None)
        .await
        .unwrap();
    let file = session_file(home.path(), from_directory(), &session);
    assert_eq!(file_lines(&file), 2_usize);
}

/// 目标项目目录与当前相同：幂等成功，文件原地不动。
#[tokio::test]
async fn relocation_to_the_same_project_directory_is_a_noop() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, from_directory(), None)
        .await
        .unwrap();
    store
        .append_entry(&session, message_entry("first"), None, None)
        .await
        .unwrap();
    let file = session_file(home.path(), from_directory(), &session);

    store
        .relocate_transcript(&session, from_directory())
        .await
        .unwrap();

    assert_eq!(file_lines(&file), 1);
    assert!(file.is_file());
}

/// 目标位置已被占用：返回 BackendError，源文件保持原位（不出现半迁移）。
#[tokio::test]
async fn relocation_rejects_an_occupied_target() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, from_directory(), None)
        .await
        .unwrap();
    store
        .append_entry(&session, message_entry("first"), None, None)
        .await
        .unwrap();
    let target = session_file(home.path(), to_directory(), &session);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "{}").unwrap();

    let error = store
        .relocate_transcript(&session, to_directory())
        .await
        .unwrap_err();

    assert!(
        matches!(error, TranscriptError::BackendError { ref reason, .. } if reason.contains("already exists")),
        "目标已存在应返回 BackendError，实得 {error:?}"
    );
    assert!(
        session_file(home.path(), from_directory(), &session).is_file(),
        "迁移失败时源文件必须留在原位"
    );
}

/// 没有转录（会话从未登记、盘上也没有文件）：返回 BackendUnavailable。
#[tokio::test]
async fn relocation_without_a_transcript_is_unavailable() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();

    let error = store
        .relocate_transcript(&session, to_directory())
        .await
        .unwrap_err();

    assert!(
        matches!(error, TranscriptError::BackendUnavailable { .. }),
        "没有转录时应返回 BackendUnavailable，实得 {error:?}"
    );
}

/// 关闭持久化的后端不写盘：迁移同样按"没有转录"处理。
#[tokio::test]
async fn relocation_without_persistence_is_unavailable() {
    let home = tempfile::tempdir().unwrap();
    let mut config = JsonlStoreConfig::new(home.path());
    config.persistence_enabled = false;
    let store = JsonlStore::with_test_write_settings(config, Duration::ZERO, 1024 * 1024);
    let session = session();

    let error = store
        .relocate_transcript(&session, to_directory())
        .await
        .unwrap_err();

    assert!(
        matches!(error, TranscriptError::BackendUnavailable { .. }),
        "未持久化会话没有转录，实得 {error:?}"
    );
}

/// 迁移只搬本会话：同项目目录里其他会话的文件不受影响。
#[tokio::test]
async fn relocation_leaves_other_sessions_in_place() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let moved = session();
    let kept = session();
    for session_id in [&moved, &kept] {
        store
            .create_transcripts(session_id, from_directory(), None)
            .await
            .unwrap();
        store
            .append_entry(session_id, message_entry("hello"), None, None)
            .await
            .unwrap();
    }

    store
        .relocate_transcript(&moved, to_directory())
        .await
        .unwrap();

    assert!(session_file(home.path(), from_directory(), &kept).is_file());
    assert_eq!(
        file_lines(&session_file(home.path(), from_directory(), &kept)),
        1
    );
    assert!(session_file(home.path(), to_directory(), &moved).is_file());
}

/// 迁移与并发追加严格互斥：迁移进行中并发追加，最终只有新目录有文件、旧目录不被重建、条目不丢。
///
/// 追加的读锁覆盖"解析写入目标 → 占号入队"，迁移的写锁覆盖整个搬运。无论调度如何交错，每条追加
/// 要么在迁移前入队（条目随旧文件一起搬走），要么在迁移后解析到新登记项；旧项目目录里不会再出现
/// 只含并发条目的分裂文件。用例不断言追加与迁移的先后（由调度决定），只断言与先后无关的不变量。
///
/// 本 crate 的 tokio 没有 `rt-multi-thread` 特性，并发沿用既有写法：迁移在主线程的 current-thread
/// 运行时上跑，追写在另一个操作系统线程的同款运行时上跑，共享同一个 `JsonlStore`，两者用屏障同时
/// 起跑。多轮重复是为了让"追加解析目标"与"迁移搬文件"真正重叠。
#[test]
fn relocation_serializes_with_concurrent_appends() {
    const ROUNDS: usize = 12;
    const APPENDS: usize = 2;

    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(store(home.path()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();

    for round in 0..ROUNDS {
        let session = session();
        runtime
            .block_on(store.create_transcripts(&session, from_directory(), None))
            .unwrap();
        let start = Arc::new(Barrier::new(2));
        let appending = {
            let store = Arc::clone(&store);
            let session = session.clone();
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                start.wait();
                runtime.block_on(async {
                    for index in 0..APPENDS {
                        store
                            .append_entry(
                                &session,
                                message_entry(&format!("entry-{round}-{index}")),
                                None,
                                None,
                            )
                            .await
                            .expect("并发主链追加不得失败");
                        store
                            .append_entry(
                                &session,
                                sidechain_entry("a1", &format!("child-{round}-{index}")),
                                None,
                                None,
                            )
                            .await
                            .expect("并发子代理追加不得失败");
                    }
                });
            })
        };
        start.wait();
        runtime
            .block_on(store.relocate_transcript(&session, to_directory()))
            .unwrap_or_else(|error| panic!("第 {round} 轮：迁移不得失败，实得 {error:?}"));
        appending.join().unwrap();
        runtime.block_on(store.flush(&session)).unwrap();

        let old_file = session_file(home.path(), from_directory(), &session);
        let old_dir = session_dir(home.path(), from_directory(), &session);
        let new_file = session_file(home.path(), to_directory(), &session);
        let new_agent = session_dir(home.path(), to_directory(), &session)
            .join("subagents")
            .join("agent-a1.v2.jsonl");
        assert!(
            !old_file.exists(),
            "第 {round} 轮：迁移后旧位置不得被并发追加重建"
        );
        assert!(
            !old_dir.exists(),
            "第 {round} 轮：迁移后旧会话目录不得被并发追加重建"
        );
        assert_eq!(
            file_lines(&new_file),
            APPENDS,
            "第 {round} 轮：并发主链条目应全部落在新位置的同一个文件里"
        );
        assert_eq!(
            file_lines(&new_agent),
            APPENDS,
            "第 {round} 轮：并发子代理条目同样只落新位置"
        );
        let records = runtime
            .block_on(store.read_events(
                &TranscriptTarget::Session(session.clone()),
                &ReadParams::default(),
            ))
            .unwrap();
        assert_eq!(records.len(), APPENDS, "第 {round} 轮：迁移不得丢条目");
        let agent_records = runtime
            .block_on(store.read_events(
                &TranscriptTarget::Agent {
                    session_id: session.clone(),
                    agent_id: "a1".to_string(),
                    explicit_path: None,
                },
                &ReadParams::default(),
            ))
            .unwrap();
        assert_eq!(
            agent_records.len(),
            APPENDS,
            "第 {round} 轮：迁移不得丢子代理条目"
        );
    }
}

/// 删除与迁移并发：无论谁先拿到会话级迁移锁，结束后旧位置与新位置都不得残留转录。
///
/// 这覆盖之前的一个窗口：删除方按迁移前的路径 unlink 落空、转录残留在新目录。修复方式是删除先取
/// 同一把会话级迁移锁的写锁再解析待删路径（`store/delete.rs`）。
#[test]
fn deletion_after_relocation_leaves_no_transcript_behind() {
    const ROUNDS: usize = 12;

    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(store(home.path()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();

    for round in 0..ROUNDS {
        let session = session();
        runtime
            .block_on(store.create_transcripts(&session, from_directory(), None))
            .unwrap();
        let start = Arc::new(Barrier::new(2));
        let deleting = {
            let store = Arc::clone(&store);
            let session = session.clone();
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                start.wait();
                runtime
                    .block_on(store.delete_transcript(&session, true))
                    .expect("删除不得失败");
            })
        };
        start.wait();
        // 与删除竞速：抢在删除前面就迁移成功，否则迁移被删除栅栏拒绝——两种结果都允许。
        let _ = runtime.block_on(store.relocate_transcript(&session, to_directory()));
        deleting.join().unwrap();
        // 删除已完成（awaited 删除等真实 unlink），旧位置与新位置都必须干净。
        assert!(
            !session_file(home.path(), from_directory(), &session).exists(),
            "第 {round} 轮：旧位置不得残留转录"
        );
        assert!(
            !session_file(home.path(), to_directory(), &session).exists(),
            "第 {round} 轮：新位置不得残留转录"
        );
        assert!(
            !session_dir(home.path(), to_directory(), &session).exists(),
            "第 {round} 轮：新位置的会话目录不得残留"
        );
        let records = runtime
            .block_on(store.read_events(
                &TranscriptTarget::Session(session.clone()),
                &ReadParams::default(),
            ))
            .unwrap_or_default();
        assert!(
            records.is_empty(),
            "第 {round} 轮：删除后不得读回任何条目，实得 {}",
            records.len()
        );
    }
}

/// 子代理会话的断言定位：登记命中时同样校验父会话——缓存回答的是「转录在哪」，不是「挂在哪个
/// 父会话下」；传错父会话必须按「不属于该父会话」报不可用。
#[tokio::test]
async fn sub_session_lookup_checks_the_parent_even_when_the_session_is_registered() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let parent = session();
    let child = session();
    store
        .create_transcripts(&parent, from_directory(), None)
        .await
        .unwrap();
    store
        .create_transcripts(&child, from_directory(), Some(parent.clone()))
        .await
        .unwrap();
    store
        .append_entry(&child, message_entry("child"), None, None)
        .await
        .unwrap();
    store.flush(&child).await.unwrap();

    // 第一次按正确的父会话读取：定位成功，子会话随即登记进内存。
    let records = store
        .read_events(
            &TranscriptTarget::SubSession {
                session_id: child.clone(),
                parent_session_id: parent.clone(),
            },
            &ReadParams::default(),
        )
        .await
        .unwrap();
    assert_eq!(records.len(), 1);

    // 登记命中后父会话仍要校验：另一个父会话按不可用处理。
    let wrong = store
        .read_events(
            &TranscriptTarget::SubSession {
                session_id: child.clone(),
                parent_session_id: session(),
            },
            &ReadParams::default(),
        )
        .await;
    assert!(matches!(
        wrong,
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}

/// 没有主转录文件时删除同样清掉会话数据目录：禁用持久化的会话只有媒体与子代理内容。
///
/// 删除事务原先只在定位到主转录文件时给出待删计划，于是这种只有目录的会话删完之后
/// `{projects}/<dir>/<sid>/` 仍留在盘上。
#[test]
fn deletion_removes_the_session_dir_without_a_transcript_file() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let session_id = session();
    let dir = session_dir(home.path(), from_directory(), &session_id);
    let media = dir.join("media").join("images");
    fs::create_dir_all(&media).unwrap();
    fs::write(media.join("a.bin"), b"payload").unwrap();
    // 同项目目录下的另一个会话目录：删除只清自己的那一份。
    let other = session();
    let other_dir = session_dir(home.path(), from_directory(), &other);
    fs::create_dir_all(&other_dir).unwrap();

    let report = runtime
        .block_on(store.delete_transcript(&session_id, true))
        .unwrap();
    assert_eq!(report.file_removed, Some(false));
    assert!(!dir.exists(), "会话数据目录必须随删除一起清掉");
    assert!(other_dir.exists(), "别的会话目录不能被连带删除");
}

/// 修订号空间耗尽时必须在任何状态变更之前拒绝追加（MR906-018）：
/// 文件不变、游标不回绕、再次追加仍然被拒绝。
#[tokio::test]
async fn append_is_rejected_when_revision_space_is_exhausted() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let session = session();
    store
        .create_transcripts(&session, from_directory(), None)
        .await
        .unwrap();
    let file = session_file(home.path(), from_directory(), &session);
    let near_max = u64::MAX - 1;
    let line = format!(
        "{{\"type\":\"user\",\"uuid\":\"u-max\",\"format\":2,\"revision\":{near_max},\"msg_count\":1,\"message\":{{\"role\":\"user\",\"content\":\"last\"}}}}\n"
    );
    std::fs::write(&file, &line).unwrap();
    let before = std::fs::read(&file).unwrap();

    let error = store
        .append_entry(&session, message_entry("overflow"), None, None)
        .await
        .expect_err("revision space must be exhausted");
    assert!(
        matches!(error, TranscriptError::IoError { ref reason, .. } if reason.contains("revision space exhausted")),
        "unexpected error: {error:?}"
    );
    // 文件未被追加，游标没有回绕：第二次追加同样被拒绝，而不是写出 revision 0。
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert!(
        store
            .append_entry(&session, message_entry("overflow again"), None, None)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
}
