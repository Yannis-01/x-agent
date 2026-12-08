//! 消息箱层的契约级行为：每个发送者只写自己的分片、未读合并与游标推进、损坏分片的降级、
//! 序号在重新打开之后继续。
//!
//! 用例走真实的消息箱层，只把上游换成直连临时目录的替身（`FileSystemService`/`StorageService`/
//! `SessionMetaService` 都是真实服务句柄，`tests/support/team.rs` 有说明）。分片是磁盘上真实的
//! 文件，因此"重新打开一层能不能接着编号"得到的是真实答案。

mod support;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::{MailboxCursor, MailboxEntry};
use fs_contracts::FsErrorCode;
use support::team::TeamHarness;

use codeagent_plugin_agent_coordination::team::{Mailbox, NewMailboxEntry};

/// 一条普通文本消息的入参。
fn text_entry(sender: &str, recipient: &str, body: &str) -> NewMailboxEntry {
    NewMailboxEntry {
        sender: sender.to_owned(),
        recipient: recipient.to_owned(),
        body: Some(body.to_owned()),
        structured: None,
        request_id: None,
        expires_at: None,
    }
}

/// 读回一个分片里的全部记录（用例直接看磁盘上的字节）。
fn shard_entries(
    harness: &TeamHarness,
    team: &str,
    recipient: &str,
    sender: &str,
) -> Vec<MailboxEntry> {
    harness
        .storage
        .raw_lines(&harness.shard_path(team, recipient, sender))
        .into_iter()
        .map(|line| {
            serde_json::from_str::<MailboxEntry>(&line).expect("the shard line is a mailbox entry")
        })
        .collect()
}

#[tokio::test]
async fn each_sender_writes_only_its_own_file() {
    let harness = TeamHarness::new();
    let mailbox = harness.mailbox();

    let leader_seq = mailbox
        .append(
            "team",
            "explorer",
            "leader",
            text_entry("leader", "explorer", "from leader"),
        )
        .await
        .expect("the leader writes its own shard");
    let user_seq = mailbox
        .append(
            "team",
            "explorer",
            "user",
            text_entry("user", "explorer", "from user"),
        )
        .await
        .expect("the user writes its own shard");

    // 序号是**分片内**的：两个发送者各自从 1 开始，不会互相挤占。
    assert_eq!((leader_seq, user_seq), (1, 1));
    let leader = shard_entries(&harness, "team", "explorer", "leader");
    let user = shard_entries(&harness, "team", "explorer", "user");
    assert_eq!(leader.len(), 1, "the leader shard holds exactly one line");
    assert_eq!(user.len(), 1, "the user shard holds exactly one line");
    assert_eq!(leader[0].sender, "leader");
    assert_eq!(leader[0].recipient, "explorer");
    assert_eq!(leader[0].body.as_deref(), Some("from leader"));
    assert_eq!(user[0].body.as_deref(), Some("from user"));
    assert!(leader[0].message_id.starts_with("msg-1-"));
    assert!(
        harness.paths().mailbox_dir("team", "explorer").is_dir(),
        "the recipient directory is created on demand"
    );
}

#[tokio::test]
async fn pending_merges_senders_and_skips_read_entries() {
    let harness = TeamHarness::new();
    let mailbox = harness.mailbox();
    let session = TeamHarness::recipient_session();

    for body in ["first", "second"] {
        mailbox
            .append(
                "team",
                "explorer",
                "leader",
                text_entry("leader", "explorer", body),
            )
            .await
            .expect("the leader writes twice");
    }
    mailbox
        .append(
            "team",
            "explorer",
            "user",
            text_entry("user", "explorer", "note"),
        )
        .await
        .expect("the user writes once");

    let unread = mailbox
        .pending("team", &session, "explorer", 10)
        .await
        .expect("the mailbox is readable");
    assert_eq!(unread.len(), 3, "nothing has been read yet");
    let mut senders: Vec<&str> = unread.iter().map(|entry| entry.sender.as_str()).collect();
    senders.sort();
    assert_eq!(senders, vec!["leader", "leader", "user"]);

    mailbox
        .mark_read("team", &session, "explorer", "leader", 1)
        .await
        .expect("the cursor advances");

    let remaining = mailbox
        .pending("team", &session, "explorer", 10)
        .await
        .expect("the mailbox is readable");
    assert_eq!(remaining.len(), 2, "the read entry does not come back");
    assert!(
        remaining
            .iter()
            .all(|entry| entry.sender != "leader" || entry.seq == 2),
        "only the leader's second message is still pending"
    );
}

#[tokio::test]
async fn mark_read_advances_one_sender_only() {
    let harness = TeamHarness::new();
    let mailbox = harness.mailbox();
    let session = TeamHarness::recipient_session();
    for sender in ["leader", "user"] {
        mailbox
            .append(
                "team",
                "explorer",
                sender,
                text_entry(sender, "explorer", "body"),
            )
            .await
            .expect("each sender writes once");
    }

    mailbox
        .mark_read("team", &session, "explorer", "leader", 1)
        .await
        .expect("the leader cursor advances");

    let value = harness
        .meta
        .get(&session, "codeagent.team", "mailbox_cursor")
        .expect("the cursor lives under the team plugin key");
    let cursor: MailboxCursor =
        serde_json::from_value(value).expect("the cursor keeps its contract shape");
    assert_eq!(cursor.revision, 1);
    assert_eq!(
        cursor.cursors.keys().cloned().collect::<Vec<_>>(),
        vec!["leader".to_owned()],
        "the other sender's cursor is untouched"
    );
    assert_eq!(cursor.cursors["leader"].last_read_seq, 1);

    let remaining = mailbox
        .pending("team", &session, "explorer", 10)
        .await
        .expect("the mailbox is readable");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].sender, "user");
}

#[tokio::test]
async fn mark_read_never_moves_the_cursor_backwards() {
    let harness = TeamHarness::new();
    let mailbox = harness.mailbox();
    let session = TeamHarness::recipient_session();
    mailbox
        .append(
            "team",
            "explorer",
            "leader",
            text_entry("leader", "explorer", "body"),
        )
        .await
        .expect("the leader writes");

    mailbox
        .mark_read("team", &session, "explorer", "leader", 1)
        .await
        .expect("the cursor advances to 1");
    mailbox
        .mark_read("team", &session, "explorer", "leader", 0)
        .await
        .expect("a backwards mark is accepted as a no-op");

    let value = harness
        .meta
        .get(&session, "codeagent.team", "mailbox_cursor")
        .expect("the cursor was written");
    let cursor: MailboxCursor =
        serde_json::from_value(value).expect("the cursor keeps its contract shape");
    assert_eq!(
        cursor.cursors["leader"].last_read_seq, 1,
        "a read message must not become unread again"
    );
}

#[tokio::test]
async fn marking_read_on_a_closed_session_reports_a_metadata_failure() {
    let harness = TeamHarness::new();
    let session = TeamHarness::recipient_session();
    harness.meta.script_not_active();

    let error = harness
        .mailbox()
        .mark_read("team", &session, "explorer", "leader", 1)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::Meta { .. }),
        "an inactive session cannot persist the cursor: {error:?}"
    );
}

#[tokio::test]
async fn a_corrupt_record_is_reported_not_silently_dropped() {
    let harness = TeamHarness::new();
    harness.write_mailbox_line("team", "explorer", "leader", "{broken");
    let session = TeamHarness::recipient_session();

    let error = harness
        .mailbox()
        .pending("team", &session, "explorer", 10)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::MailboxRead { .. }),
        "an unreadable mailbox must not look empty: {error:?}"
    );
}

#[tokio::test]
async fn a_corrupt_sender_file_does_not_block_other_senders() {
    let harness = TeamHarness::new();
    let session = TeamHarness::recipient_session();
    harness
        .mailbox()
        .append(
            "team",
            "explorer",
            "leader",
            text_entry("leader", "explorer", "hello"),
        )
        .await
        .expect("the leader writes");
    harness.write_mailbox_line("team", "explorer", "ghost", "{broken");

    let pending = harness
        .mailbox()
        .pending("team", &session, "explorer", 10)
        .await
        .expect("one corrupt shard does not fail the whole mailbox");

    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].sender, "leader");
    assert_eq!(pending[0].body.as_deref(), Some("hello"));
}

#[tokio::test]
async fn an_empty_mailbox_is_not_an_error() {
    let harness = TeamHarness::new();
    let session = TeamHarness::recipient_session();

    let pending = harness
        .mailbox()
        .pending("team", &session, "nobody", 10)
        .await
        .expect("a mailbox that was never created holds no messages");

    assert!(pending.is_empty());
}

#[tokio::test]
async fn a_directory_level_failure_is_reported_not_read_as_empty() {
    // 裁决 56：目录本身列不出来（权限、I/O）是读取失败，不能读成"没有消息"。
    let harness = TeamHarness::new();
    let session = TeamHarness::recipient_session();
    harness
        .mailbox()
        .append(
            "team",
            "explorer",
            "leader",
            text_entry("leader", "explorer", "hello"),
        )
        .await
        .expect("the leader writes so the recipient directory exists");

    harness.fs.fail_next_list_dir(FsErrorCode::PermissionDenied);
    let error = harness
        .mailbox()
        .pending("team", &session, "explorer", 10)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::MailboxRead { .. }),
        "a directory-level failure must not look like an empty mailbox: {error:?}"
    );
}

#[tokio::test]
async fn a_mailbox_path_that_is_not_a_directory_is_a_read_failure() {
    // `NotDirectory` 是配置错误（路径存在但不是目录），不是"没有消息"。
    let harness = TeamHarness::new();
    let session = TeamHarness::recipient_session();
    harness.fs.fail_next_list_dir(FsErrorCode::NotDirectory);

    let error = harness
        .mailbox()
        .pending("team", &session, "explorer", 10)
        .await
        .unwrap_err();

    assert!(
        matches!(error, AgentCoordinationError::MailboxRead { .. }),
        "a non-directory mailbox path is a read failure: {error:?}"
    );
}

#[tokio::test]
async fn the_seq_continues_from_the_files_last_entry_after_a_restart() {
    let harness = TeamHarness::new();
    let first = harness.mailbox();
    assert_eq!(
        first
            .append(
                "team",
                "explorer",
                "leader",
                text_entry("leader", "explorer", "one")
            )
            .await
            .expect("the first message is written"),
        1
    );
    assert_eq!(
        first
            .append(
                "team",
                "explorer",
                "leader",
                text_entry("leader", "explorer", "two")
            )
            .await
            .expect("the second message is written"),
        2
    );

    // "重启"：重新构造一层，只能从磁盘上的分片得知下一个序号。
    let reopened = harness.mailbox();
    assert_eq!(
        reopened
            .append(
                "team",
                "explorer",
                "leader",
                text_entry("leader", "explorer", "three")
            )
            .await
            .expect("the third message is written"),
        3
    );

    let entries = shard_entries(&harness, "team", "explorer", "leader");
    assert_eq!(
        entries.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(entries[2].body.as_deref(), Some("three"));
}

#[tokio::test]
async fn pending_is_bounded_by_the_requested_limit() {
    let harness = TeamHarness::new();
    let mailbox = harness.mailbox();
    let session = TeamHarness::recipient_session();
    for index in 0..3 {
        mailbox
            .append(
                "team",
                "explorer",
                "leader",
                text_entry("leader", "explorer", &format!("body {index}")),
            )
            .await
            .expect("the leader writes");
    }

    let bounded = mailbox
        .pending("team", &session, "explorer", 2)
        .await
        .expect("the mailbox is readable");

    assert_eq!(bounded.len(), 2);
}
