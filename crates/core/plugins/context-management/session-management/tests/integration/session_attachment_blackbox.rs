//! 附件条目落盘的黑盒验证：只经公开 API 与真实 `transcript-jsonl` 后端（真实文件）走完
//! 「创建会话 → 追加附件消息 → 落盘 → 重启 → 读回」全链路，不替换转录实现。
//!
//! 与 `codeagent_session` 的区别：那里用内存后端替身，这里用的是产品后端
//! （`JsonlStore` + 真实 JSONL 文件），断言的是磁盘上真正写出的行以及重启后的投影。

use crate::support;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::MessageHeadExt;
use support::*;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session::Session;
use codeagent_plugin_session_management::codeagent::session::config::sanitize_path;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig,
};
use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::session::session::{CreateSessionParams, SessionApi};
use context_management_contracts::session::{AttachmentMessage, Message, MessageHead, MessageId};
use context_management_contracts::transcript::TranscriptApi;
use context_management_contracts::transcript::service::TranscriptService;
use core_contracts::SessionId;
use serde_json::{Value, json};

/// 单测写盘上限：远大于测试条目，只用来构造零延迟的写入配置。
const WRITE_LIMIT: usize = 100 * 1024 * 1024;
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 会话文件：`{config_home}/projects/{sanitize(cwd)}/{session_id}.v2.jsonl`。
fn session_file(home: &std::path::Path, cwd: &std::path::Path, session: &SessionId) -> PathBuf {
    home.join("projects")
        .join(sanitize_path(&stored_cwd(cwd)))
        .join(format!("{session}.v2.jsonl"))
}

/// 用同一份配置根重建整个会话栈：模拟进程重启（磁盘上的转录是唯一共享状态）。
fn open_session_stack(home: &std::path::Path) -> Session {
    let store = JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::ZERO,
        WRITE_LIMIT,
    );
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(store))
        .expect("a fresh transcript accepts its first backend");
    let pending = transcript.pending_inits();
    let (meta_service, _) = meta_service();
    Session::new(
        std::sync::Arc::new(TranscriptService {
            api: Box::new(transcript),
        }),
        meta_service,
        std::sync::Arc::new(RecordingEventSink {
            events: std::sync::Arc::default(),
            fail: std::sync::Arc::default(),
        }),
        test_config(home),
        pending,
    )
}

/// 磁盘上的全部条目行（已剥离 v2 版本头）。
fn disk_entries(path: &std::path::Path) -> Vec<Value> {
    let text = fs::read_to_string(path).expect("session file exists");
    let mut lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line is JSON"))
        .collect();
    if lines.first().is_some_and(|line| line["type"] == "format") {
        lines.remove(0);
    }
    lines
}

#[tokio::test]
async fn an_attachment_message_is_persisted_as_a_type_attachment_entry_and_survives_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let content = json!("Today's date is 2026-12-08.");

    // ① 第一个进程：创建会话并追加一条附件消息。
    let session = open_session_stack(home.path());
    session
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(workspace.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let attachment = Message::Attachment(AttachmentMessage {
        head: MessageHead {
            id: MessageId("msg-attachment".into()),
            ..MessageHead::new()
        },
        subtype: attachment_subtype::DATE_CHANGE.to_owned(),
        content: content.clone(),
        part_kind: None,
    });
    session
        .append_message(&session_id, attachment, None)
        .await
        .unwrap();
    let written = session
        .get_session_messages(&session_id, None)
        .unwrap()
        .messages
        .into_iter()
        .find(|message| matches!(message, Message::Attachment(_)))
        .expect("attachment message is in the live view");
    let uuid = written.head().uuid.clone();
    drop(session);

    // ② 磁盘形态：`type=attachment`，提供方类型与内容收在内层 `message` 里。
    let file = session_file(home.path(), &workspace, &session_id);
    let entries = disk_entries(&file);
    let attachment_entry = entries
        .iter()
        .find(|entry| entry["uuid"] == uuid.as_str())
        .unwrap_or_else(|| panic!("attachment entry {uuid} is on disk: {entries:?}"));
    assert_eq!(attachment_entry["type"], "attachment");
    assert_eq!(
        attachment_entry["message"]["type"],
        attachment_subtype::DATE_CHANGE
    );
    assert_eq!(attachment_entry["message"]["content"], content);
    assert!(
        attachment_entry.get("subtype").is_none(),
        "attachment entries carry no top-level provider type: {attachment_entry}"
    );
    assert_eq!(attachment_entry["message"]["content"], content);

    // ③ 第二个进程：只凭磁盘重启，附件消息按附件消息读回，提供方类型与内容原样保留。
    let session = open_session_stack(home.path());
    session.open_session(&session_id, None, None).await.unwrap();
    let view = session.get_session_messages(&session_id, None).unwrap();
    let restored = view
        .messages
        .iter()
        .find(|message| message.head().uuid == uuid)
        .expect("the attachment entry is projected back into the view");
    let Message::Attachment(body) = restored else {
        panic!("the restored entry must be an attachment message: {restored:?}");
    };
    assert_eq!(body.subtype, attachment_subtype::DATE_CHANGE);
    assert_eq!(body.content, content);
    assert!(
        !restored.head().id.0.is_empty(),
        "restore assigns a message id to envelope-less entries"
    );
}
