//! 消息头 `meta` 与转录条目顶层字段的往返。

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{ConversationMessageExt, MessageHeadExt};
use std::collections::BTreeMap;
use std::path::Path;

use codeagent_plugin_session_management::codeagent::session::codec::{
    Projected, message_entry, project,
};
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageId,
};
use serde_json::{Value, json};

fn message() -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "summary".into(),
    }]);
    body.synthesized = true;
    body.head = MessageHead {
        id: MessageId("compact-summary-op".into()),
        uuid: "u".into(),
        timestamp: "2026-12-05T00:00:00Z".into(),
        meta: BTreeMap::from([
            ("isCompactSummary".into(), Value::Bool(true)),
            ("futureFlag".into(), Value::String("kept".into())),
        ]),
        ..MessageHead::new()
    };
    Message::User(body)
}

#[test]
fn message_meta_is_flattened_into_transcript_fields() {
    let input = message_entry(&message(), Path::new("/w"));
    let value = serde_json::to_value(input).unwrap();
    assert_eq!(value["isCompactSummary"], json!(true), "{value}");
    assert_eq!(value["futureFlag"], json!("kept"));
    assert!(value.get("meta").is_none());
}

#[test]
fn unknown_transcript_fields_are_collected_into_message_meta() {
    let entry = json!({
        "type": "user",
        "uuid": "u",
        "timestamp": "2026-12-05T00:00:00Z",
        "isCompactSummary": true,
        "futureFlag": "kept",
        "message": {
            "id": "compact-summary-op",
            "content": [{ "part_type": "text", "text": "summary" }]
        }
    });
    let Projected::Message(message) = project(&entry) else {
        panic!("must project");
    };
    assert_eq!(message.head().meta["isCompactSummary"], json!(true));
    assert_eq!(message.head().meta["futureFlag"], json!("kept"));
}
