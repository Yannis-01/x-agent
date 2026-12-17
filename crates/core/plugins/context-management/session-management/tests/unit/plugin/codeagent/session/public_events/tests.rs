//! 会话与消息投影的字段组装：对外载荷与迁移前一致。

use super::*;
use context_management_contracts::session::session_meta::MetaChangedEntry;
use context_management_contracts::transcript::transcript::MetadataEventSource;
use context_management_contracts::{
    ToolCallId,
    session::{ConversationMessage, ConversationMessageExt, MessageBlock, MessageId},
};
use serde_json::{Value, json};
use std::path::Path;

fn facts() -> SessionFacts {
    SessionFacts {
        directory: "/proj".into(),
        created_at: 1000.0,
        updated_at: 2000.0,
        parent_session_id: None,
        parent_type: None,
    }
}

/// 子代理会话的登记事实：父会话与形态都已确认。
fn child_facts() -> SessionFacts {
    SessionFacts {
        parent_session_id: Some("parent".into()),
        parent_type: Some(context_management_contracts::session::ParentType::Parent),
        ..facts()
    }
}

fn changed(name: &str, value: Value) -> MetaChangedEntry {
    MetaChangedEntry {
        plugin_name: "test-plugin".into(),
        name: name.into(),
        value: Some(value),
        source: MetadataEventSource::Set,
        transcript_revision: 1,
        metadata_projection_revision: 1,
    }
}

#[test]
fn a_changed_key_is_carried_in_metadata_and_known_keys_mirror_top_level_fields() {
    let info = session_info(
        "s1",
        &facts(),
        "t",
        &[
            changed("scratch", json!("x")),
            changed("custom_title", json!("Fix login")),
            changed("first_prompt", json!("帮我看下登录")),
            changed("tag", json!("archived")),
            changed("permission_mode", json!("plan")),
        ],
    );

    assert_eq!(info["metadata"]["scratch"], json!("x"));
    assert_eq!(info["customTitle"], json!("Fix login"));
    assert_eq!(info["firstPrompt"], json!("帮我看下登录"));
    assert_eq!(info["tag"], json!("archived"));
    assert_eq!(info["permission_mode"], json!("plan"));
    assert_eq!(info["directory"], "/proj");
    assert_eq!(info["time"]["created"], 1000.0);
    assert_eq!(info["time"]["updated"], 2000.0);
}

fn message(
    wrap: fn(ConversationMessage) -> Message,
    id: &str,
    blocks: Vec<MessageBlock>,
) -> Message {
    let mut message = wrap(ConversationMessage::new(blocks));
    message.head_mut().id = MessageId(id.to_owned());
    message
}

#[test]
fn user_input_projects_visible_text_in_order_with_transcript_part_ids() {
    let sessions = SessionFactsCache::default();
    sessions.insert("s", SessionEntry::default());
    let mut user = message(
        Message::User,
        "u",
        vec![
            MessageBlock::Text {
                text: "输入".into(),
            },
            MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new("c"),
                content: "secret".into(),
                is_error: false,
            },
            MessageBlock::Text {
                text: "第二段".into(),
            },
        ],
    );
    let records = created_notifications(&sessions, "s", &user);
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].event_type, "message.created");
    for (event, expected_index, expected_text) in
        [(&records[1], 0, "输入"), (&records[2], 2, "第二段")]
    {
        assert_eq!(event.event_type, "message.part.updated");
        assert_eq!(
            event.payload["part"],
            crate::codeagent::session::view::text_part("s", "u", expected_index, expected_text)
        );
    }
    assert!(
        records
            .iter()
            .all(|n| !n.payload.to_string().contains("secret"))
    );
    user.head_mut().id = MessageId("hidden".into());
    user.head_mut().is_mute = true;
    assert!(created_notifications(&sessions, "s", &user).is_empty());
    assert!(message_body_info(&user, "s", None).is_none());
    let assistant = message(Message::Assistant, "a", vec![]);
    let reply = created_notifications(&sessions, "s", &assistant);
    assert_eq!(reply[0].payload["info"]["parentID"], "u");
    user.head_mut().is_mute = false;
    user.head_mut().is_persist = false;
    assert_eq!(created_notifications(&sessions, "s", &user).len(), 1);
    user.head_mut().is_persist = true;
    user.head_mut()
        .meta
        .insert("isCompactSummary".into(), json!(true));
    assert_eq!(created_notifications(&sessions, "s", &user).len(), 1);
}

#[test]
fn message_info_puts_identity_fields_directly_in_info() {
    let user = message(
        Message::User,
        "m-1",
        vec![MessageBlock::Text { text: "hi".into() }],
    );
    let info = message_info(&user, "s", None).unwrap();
    assert_eq!(info["id"], "m-1", "{info}");
    assert_eq!(info["sessionID"], "s", "{info}");
    assert_eq!(info["role"], "user", "{info}");
    assert!(info["parentID"].is_null(), "{info}");
    assert!(
        info.get("message").is_none(),
        "content travels in message.updated: {info}"
    );

    let assistant = message(
        Message::Assistant,
        "m-2",
        vec![MessageBlock::Text {
            text: "hello".into(),
        }],
    );
    let info = message_info(&assistant, "s", Some("m-1")).unwrap();
    assert_eq!(info["role"], "assistant", "{info}");
    assert_eq!(info["parentID"], "m-1", "{info}");

    let system = message(Message::System, "m-0", vec![]);
    assert!(message_info(&system, "s", None).is_none());
}

#[test]
fn tool_results_are_reported_as_the_message_the_next_reply_answers() {
    let result = message(
        Message::Tool,
        "m-3",
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("c-1"),
            content: "hello".into(),
            is_error: false,
        }],
    );
    let info = message_info(&result, "s", None).unwrap();
    assert_eq!(info["role"], "user", "{info}");
}

#[test]
fn message_body_info_is_a_complete_message_that_names_its_parent() {
    let assistant = message(
        Message::Assistant,
        "m-2",
        vec![MessageBlock::Text {
            text: "hello".into(),
        }],
    );
    // SDK 契约只接受完整的消息结构：客户端靠 `sessionID` 和 `parentID` 把回复归到一轮，
    // 嵌套的 `message` 字段会让整条事件无法解码。
    let info = message_body_info(&assistant, "s", Some("m-1")).unwrap();
    assert_eq!(info["id"], "m-2", "{info}");
    assert_eq!(info["sessionID"], "s", "{info}");
    assert_eq!(info["role"], "assistant", "{info}");
    assert_eq!(info["parentID"], "m-1", "{info}");
    assert!(info.get("message").is_none(), "{info}");

    let system = message(Message::System, "m-0", vec![]);
    assert!(message_body_info(&system, "s", None).is_none());
}

fn usage() -> ContextUsage {
    ContextUsage {
        input_usage: 12,
        output_usage: 3,
        cache_usage: 9,
        estimate_total_usage: 14,
        context_window: 200_000,
    }
}

/// 轮尾用量通知必须同时给出「已用」和「窗口」：客户端只有两者都在时才能换算占用比例，
/// 少一项就整条丢弃（侧栏保持上一轮的数字）。
#[test]
fn context_usage_carries_the_measured_tokens_and_the_current_window() {
    let payload = context_usage_payload(
        &context_management_contracts::SessionId::from("s1"),
        &usage(),
        Some(&facts()),
    );
    assert_eq!(payload["sessionID"], json!("s1"), "{payload}");
    assert_eq!(payload["info"]["id"], json!("s1"), "{payload}");
    assert_eq!(payload["info"]["tokens"]["input"], json!(12.0), "{payload}");
    assert_eq!(payload["info"]["tokens"]["output"], json!(3.0), "{payload}");
    assert_eq!(
        payload["info"]["tokens"]["cache"]["read"],
        json!(9.0),
        "{payload}"
    );
    assert_eq!(
        payload["info"]["tokens"]["contextTokens"],
        json!(14.0),
        "{payload}"
    );
    assert_eq!(
        payload["info"]["tokens"]["contextWindow"],
        json!(200_000.0),
        "{payload}"
    );
    assert!(payload["info"].get("parentID").is_none(), "{payload}");
}

/// 子代理会话的用量通知沿用登记的父子关系，客户端合并这条 `session.updated` 时不会把
/// 父会话覆盖成未知。
#[test]
fn context_usage_carries_the_parent_of_a_child_session() {
    let payload = context_usage_payload(
        &context_management_contracts::SessionId::from("child"),
        &usage(),
        Some(&child_facts()),
    );
    assert_eq!(payload["info"]["parentID"], json!("parent"), "{payload}");
    assert_eq!(payload["info"]["parentType"], json!("parent"), "{payload}");
}

/// 工作目录是客户端绑定样本的依据：会话没登记过目录时不写这个键，而不是写空串。
#[test]
fn context_usage_omits_the_directory_when_the_session_was_never_registered() {
    let payload = context_usage_payload(
        &context_management_contracts::SessionId::from("s1"),
        &usage(),
        None,
    );
    assert!(payload["info"].get("directory").is_none(), "{payload}");
    let payload = context_usage_payload(
        &context_management_contracts::SessionId::from("s1"),
        &usage(),
        Some(&facts()),
    );
    assert_eq!(payload["info"]["directory"], json!("/proj"), "{payload}");
}

/// `session.deleted` 必须带完整的会话结构：客户端按类型解码，缺字段会连事件一起丢弃，
/// 删除就永远感知不到。
#[test]
fn session_deleted_carries_a_complete_session_info() {
    let payload = session_deleted_payload("s1", Some(facts()), None, Some("Fix login"), None, None);
    assert_eq!(payload["sessionID"], json!("s1"), "{payload}");
    let info = &payload["info"];
    assert_eq!(info["id"], json!("s1"), "{payload}");
    assert_eq!(info["directory"], json!("/proj"), "{payload}");
    assert_eq!(info["title"], json!("Fix login"), "{payload}");
    assert_eq!(info["time"]["created"], json!(1000.0), "{payload}");
    assert_eq!(info["time"]["updated"], json!(2000.0), "{payload}");
    for key in ["slug", "projectID", "version"] {
        assert!(info.get(key).is_some(), "missing {key}: {payload}");
    }
}

/// 会话不在本代次登记表里时用关闭载荷的 `cwd` 兜底，标题回退默认值而不是空串。
#[test]
fn session_deleted_falls_back_to_the_close_cwd_and_the_default_title() {
    let payload = session_deleted_payload("s1", None, Some(Path::new("/closed")), None, None, None);
    assert_eq!(payload["info"]["directory"], json!("/closed"), "{payload}");
    assert_eq!(payload["info"]["title"], json!(DEFAULT_TITLE), "{payload}");

    let payload = session_deleted_payload("s1", None, None, Some("   "), None, None);
    assert_eq!(payload["info"]["directory"], json!(""), "{payload}");
    assert_eq!(payload["info"]["title"], json!(DEFAULT_TITLE), "{payload}");
}

/// 关闭载荷里的父子关系优先于缓存：重启后补登记的会话，缓存里未必还有父会话。
#[test]
fn session_deleted_prefers_the_close_payload_parent() {
    let parent = context_management_contracts::SessionId::from("parent");
    let payload = session_deleted_payload(
        "child",
        None,
        Some(Path::new("/closed")),
        None,
        Some(&parent),
        Some(context_management_contracts::session::ParentType::Parent),
    );
    assert_eq!(payload["info"]["parentID"], json!("parent"), "{payload}");
    assert_eq!(payload["info"]["parentType"], json!("parent"), "{payload}");
}

/// `session.created` 的 `info` 从登记事实里带出父子关系；普通主会话不写这两个键。
#[test]
fn session_info_carries_the_parent_only_for_a_child_session() {
    let child = session_info("child", &child_facts(), "t", &[]);
    assert_eq!(child["parentID"], json!("parent"), "{child}");
    assert_eq!(child["parentType"], json!("parent"), "{child}");

    let root = session_info("root", &facts(), "t", &[]);
    assert!(root.get("parentID").is_none(), "{root}");
    assert!(root.get("parentType").is_none(), "{root}");
}
