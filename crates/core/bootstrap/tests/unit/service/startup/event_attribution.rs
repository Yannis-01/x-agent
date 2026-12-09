//! 消息事件与权限请求的归属：客户端按这些字段把回复归到对应的一轮。
use crate::service::context_events;
use context_management_contracts::{
    pending_deps::ToolUseId,
    session::{Message, MessageBlock, MessageId, MessageKind, MessageRole},
};
use serde_json::json;
use std::path::PathBuf;

use super::super::{ServiceSession, ServiceSessions, complete_tool_message_id};

fn message(role: MessageRole, id: &str, blocks: Vec<MessageBlock>) -> Message {
    Message {
        id: MessageId(id.to_owned()),
        uuid: String::new(),
        role,
        kind: MessageKind::Conversation,
        content: blocks,
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: false,
        is_mute: false,
        meta: Default::default(),
    }
}

fn sessions() -> ServiceSessions {
    let sessions = ServiceSessions::default();
    sessions.insert(
        "s",
        ServiceSession {
            cwd: PathBuf::new(),
            created_at: 0.0,
            closed_at: None,
            ..Default::default()
        },
    );
    sessions
}

#[test]
fn message_info_puts_identity_fields_directly_in_info() {
    let user = message(
        MessageRole::User,
        "m-1",
        vec![MessageBlock::Text("hi".into())],
    );
    let info = context_events::message_info(&user, "s", None).unwrap();
    assert_eq!(info["id"], "m-1", "{info}");
    assert_eq!(info["sessionID"], "s", "{info}");
    assert_eq!(info["role"], "user", "{info}");
    assert!(info["parentID"].is_null(), "{info}");
    assert!(
        info.get("message").is_none(),
        "content travels in message.updated: {info}"
    );

    let assistant = message(
        MessageRole::Assistant,
        "m-2",
        vec![MessageBlock::Text("hello".into())],
    );
    let info = context_events::message_info(&assistant, "s", Some("m-1")).unwrap();
    assert_eq!(info["role"], "assistant", "{info}");
    assert_eq!(info["parentID"], "m-1", "{info}");

    let system = message(MessageRole::System, "m-0", vec![]);
    assert!(context_events::message_info(&system, "s", None).is_none());
}

#[test]
fn tool_results_are_reported_as_the_message_the_next_reply_answers() {
    let result = message(
        MessageRole::Tool,
        "m-3",
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolUseId("c-1".into()),
            content: "hello".into(),
            is_error: false,
        }],
    );
    let info = context_events::message_info(&result, "s", None).unwrap();
    assert_eq!(info["role"], "user", "{info}");

    let sessions = sessions();
    let user = message(MessageRole::User, "m-1", vec![]);
    sessions.note_user_message("s", &user.id.0);
    sessions.note_user_message("s", &result.id.0);
    assert_eq!(sessions.parent_for_assistant("s").as_deref(), Some("m-3"));
}

#[test]
fn message_body_info_carries_the_full_content() {
    let assistant = message(
        MessageRole::Assistant,
        "m-2",
        vec![
            MessageBlock::Text("hello".into()),
            MessageBlock::Thinking("hmm".into()),
        ],
    );
    let info = context_events::message_body_info(&assistant).unwrap();
    assert_eq!(info["type"], "assistant", "{info}");
    assert_eq!(info["message"]["id"], "m-2", "{info}");
    assert_eq!(
        info["message"]["content"],
        json!([{ "type": "text", "text": "hello" }, { "type": "thinking", "text": "hmm" }]),
        "{info}"
    );
}

#[test]
fn permission_request_gets_the_message_that_made_the_tool_call() {
    let sessions = sessions();
    let call = message(
        MessageRole::Assistant,
        "m-2",
        vec![MessageBlock::ToolUse {
            id: ToolUseId("c-1".into()),
            name: "Bash".into(),
            input: json!({ "command": "echo hello" }),
        }],
    );
    sessions.note_tool_calls("s", &call);
    assert_eq!(
        sessions.message_for_tool_call("s", "c-1").as_deref(),
        Some("m-2")
    );
    assert_eq!(sessions.message_for_tool_call("s", "c-unknown"), None);

    let mut payload =
        json!({ "sessionID": "s", "id": "r-1", "tool": { "callID": "c-1", "messageID": null } });
    complete_tool_message_id(&sessions, "s", &mut payload);
    assert_eq!(payload["tool"]["messageID"], "m-2", "{payload}");

    let mut unknown = json!({ "sessionID": "s", "id": "r-2", "tool": { "callID": "c-unknown", "messageID": null } });
    complete_tool_message_id(&sessions, "s", &mut unknown);
    assert!(unknown["tool"].is_null(), "{unknown}");

    let mut given =
        json!({ "sessionID": "s", "id": "r-3", "tool": { "callID": "c-1", "messageID": "m-9" } });
    complete_tool_message_id(&sessions, "s", &mut given);
    assert_eq!(given["tool"]["messageID"], "m-9", "{given}");
}
