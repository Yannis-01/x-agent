//! `Message.meta` 与转录条目顶层字段的往返。

use std::collections::BTreeMap;
use std::path::Path;

use codeagent_plugin_session_management::codeagent::session::codec::{
    message_entry, project, Projected,
};
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole,
};
use serde_json::{Value, json};

fn message() -> Message {
    Message {
        id: MessageId("compact-summary-op".into()),
        uuid: "u".into(),
        role: MessageRole::User,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text("summary".into())],
        timestamp: "2026-12-05T00:00:00Z".into(),
        model_response_id: None,
        usage: None,
        synthesized: true,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: BTreeMap::from([
            ("isCompactSummary".into(), Value::Bool(true)),
            ("futureFlag".into(), Value::String("kept".into())),
        ]),
    }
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
            "role": "user",
            "kind": "conversation",
            "content": [{ "type": "text", "text": "summary" }]
        }
    });
    let Projected::Message(message) = project(&entry) else {
        panic!("must project");
    };
    assert_eq!(message.meta["isCompactSummary"], json!(true));
    assert_eq!(message.meta["futureFlag"], json!("kept"));
}
