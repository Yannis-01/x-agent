//! `MailboxLayer` 的纯函数：未读判定、归并排序、消息标识与分片名解析。
//!
//! 这些用例不需要上游服务，因此用 `super::*` 直接测私有辅助函数；入口见
//! `src/team/mailbox.rs` 里的 `#[cfg(test)] #[path]`。端到端行为（投递、扫描、游标）在
//! `tests/team_mailbox.rs`。

use std::collections::BTreeMap;
use std::ffi::OsStr;

use chrono::{TimeZone, Utc};

use super::*;

/// 一条消息：只需发送者与序号，时间与正文取固定值。
fn entry(sender: &str, seq: u64) -> MailboxEntry {
    let stamp = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    MailboxEntry {
        seq,
        message_id: format!("msg-{seq}-fixed"),
        sender: sender.to_owned(),
        recipient: "explorer".to_owned(),
        body: Some(format!("{sender} {seq}")),
        structured: None,
        request_id: None,
        expires_at: None,
        timestamp: stamp,
    }
}

/// 一个带单个发送者位置的游标。
fn cursor(sender: &str, last_read_seq: u64) -> MailboxCursor {
    MailboxCursor {
        revision: 1,
        cursors: BTreeMap::from([(
            sender.to_owned(),
            SenderCursor {
                last_read_seq,
                read_at: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
            },
        )]),
    }
}

#[test]
fn an_empty_cursor_reads_everything() {
    let cursor = empty_cursor();

    assert_eq!(cursor.revision, 0);
    assert!(cursor.cursors.is_empty());
    assert!(unread(&cursor, &entry("leader", 1)));
}

#[test]
fn entries_at_or_below_the_cursor_are_read() {
    let cursor = cursor("leader", 2);

    assert!(
        !unread(&cursor, &entry("leader", 1)),
        "an older entry is read"
    );
    assert!(
        !unread(&cursor, &entry("leader", 2)),
        "the cursor entry is read"
    );
    assert!(
        unread(&cursor, &entry("leader", 3)),
        "a newer entry is unread"
    );
    assert!(
        unread(&cursor, &entry("user", 1)),
        "another sender has its own position"
    );
}

#[test]
fn pending_entries_are_merged_by_time_sender_and_seq() {
    // 同一时刻的消息按发送者名排，同一发送者的按序号排——顺序是确定的。
    let mut later = entry("leader", 1);
    later.timestamp = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 6).unwrap();
    let first = entry("user", 1);
    let second = entry("leader", 2);
    let halves = vec![second.clone(), later.clone(), first.clone()];

    let merged = merge_pending(halves, 10);

    assert_eq!(
        merged
            .iter()
            .map(|entry| (entry.sender.as_str(), entry.seq))
            .collect::<Vec<_>>(),
        vec![("leader", 2), ("user", 1), ("leader", 1)]
    );
}

#[test]
fn a_limit_truncates_the_merged_view() {
    let entries = vec![entry("leader", 1), entry("leader", 2), entry("leader", 3)];

    assert_eq!(merge_pending(entries.clone(), 2).len(), 2);
    assert_eq!(merge_pending(entries, 0).len(), 0);
}

#[test]
fn a_message_id_carries_its_sequence() {
    let first = next_message_id(7);
    let second = next_message_id(7);

    assert!(
        first.starts_with("msg-7-"),
        "the id starts with its sequence"
    );
    assert_ne!(first, second, "two messages never share an id");
}

#[test]
fn only_jsonl_names_are_mailbox_shards() {
    assert_eq!(sender_of(OsStr::new("leader.jsonl")), Some("leader"));
    assert_eq!(sender_of(OsStr::new("explorer.jsonl")), Some("explorer"));
    assert_eq!(sender_of(OsStr::new("leader.json")), None);
    assert_eq!(sender_of(OsStr::new("leader")), None);
}

#[test]
fn only_a_missing_mailbox_directory_reads_as_empty() {
    let code = |code| FsError::new(code, "scripted");
    assert!(missing(&code(FsErrorCode::NotFound)));
    // 路径存在但不是目录：配置错误，必须报读取失败（裁决 56）。
    assert!(!missing(&code(FsErrorCode::NotDirectory)));
    assert!(!missing(&code(FsErrorCode::PermissionDenied)));
}

#[test]
fn upstream_storage_failures_are_reported_without_paths() {
    let detail = storage_detail(
        "the mailbox shard could not be read",
        &StorageError::FileNotFound,
    );

    assert_eq!(
        detail,
        "the mailbox shard could not be read: the mailbox shard does not exist"
    );
    assert!(!detail.contains('/'), "no local path leaks into the detail");
}

#[test]
fn a_metadata_failure_is_named_by_kind_only() {
    // 裁决 58：日志只放"类别"，上游原文（可能含本机路径）不出现。
    let kinds = [
        MetaError::Rejected {
            plugin_name: "codeagent.team".to_owned(),
            name: "mailbox_cursor".to_owned(),
            reason: "/home/someone/secret".to_owned(),
        },
        MetaError::Persist {
            name: "mailbox_cursor".to_owned(),
            reason: "/home/someone/secret".to_owned(),
        },
        MetaError::Stale {
            expected: 1,
            actual: 2,
        },
        MetaError::NotActive {
            session_id: "session".to_owned(),
        },
    ];

    assert_eq!(
        kinds.iter().map(meta_kind).collect::<Vec<_>>(),
        vec!["rejected", "persist", "stale", "not_active"]
    );
    for kind in kinds.iter().map(meta_kind) {
        assert!(
            !kind.contains('/') && !kind.contains('\\'),
            "a log attribute must never carry a path: {kind}"
        );
    }
}
