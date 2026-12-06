//! The three question events must decode strictly into the `core_wire` contract types
//! (`deny_unknown_fields` on every struct, optional fields omitted rather than `null`).
//!
//! The frames below were captured from a real run; the server builds them so that every
//! optional field is absent when it has no value, which is what the contract requires.

use core_wire::events::question::{
    EventQuestionAsked, EventQuestionRejected, EventQuestionReplied,
};

fn asked_frame() -> serde_json::Value {
    serde_json::json!({
        "id": "question-turn-9bab24e14a34a7637de2fa014f5b8cb4:QuestionAsked",
        "type": "question.asked",
        "properties": {
            "id": "question-turn-9bab24e14a34a7637de2fa014f5b8cb4",
            "sessionID": "session-1796464864250-837f1d",
            "questions": [{
                "header": "确认",
                "multiSelect": false,
                "options": [
                    {"description": "系统级编程语言，强调内存安全与零成本抽象", "label": "Rust"},
                    {"description": "JavaScript 的超集，提供静态类型检查", "label": "TypeScript"}
                ],
                "question": "在 Rust 和 TypeScript 中，你更喜欢哪个？"
            }],
            "tool": {"callID": "call_-7017253976366114389", "messageID": "runtime-1-i1-r1"},
            "agent_id": "session-1796464864250-837f1d"
        }
    })
}

#[test]
fn live_question_asked_frame_matches_the_wire_contract() {
    let frame: EventQuestionAsked = serde_json::from_value(asked_frame()).unwrap();
    let props = &frame.properties;
    assert_eq!(props.questions.len(), 1);
    assert_eq!(props.questions[0].options.len(), 2);
    assert_eq!(props.questions[0].multi_select, Some(false));
    assert_eq!(
        props.tool.as_ref().unwrap().call_id,
        "call_-7017253976366114389"
    );
    // Absent, not null: the contract does not accept null for these.
    assert!(props.agent_name.is_none());
    assert!(props.agent_color.is_none());
}

#[test]
fn live_question_replied_frame_matches_the_wire_contract() {
    let frame: EventQuestionReplied = serde_json::from_value(serde_json::json!({
        "id": "question-turn-21c9ad521e3a2fa3d1a8735615801e13:QuestionReplied",
        "type": "question.replied",
        "properties": {
            "sessionID": "session-1796464874075-a44039",
            "requestID": "question-turn-21c9ad521e3a2fa3d1a8735615801e13",
            "answers": [["Rust"]]
        }
    }))
    .unwrap();
    assert_eq!(frame.properties.answers, vec![vec!["Rust".to_owned()]]);
}

#[test]
fn live_question_rejected_frame_matches_the_wire_contract() {
    // A user rejection carries no reason, so the key is absent.
    let frame: EventQuestionRejected = serde_json::from_value(serde_json::json!({
        "id": "question-turn-7dbc34bdf98750dfdbfb4e72fad76ba8:QuestionRejected",
        "type": "question.rejected",
        "properties": {
            "sessionID": "session-1796464980912-554a24",
            "requestID": "question-turn-7dbc34bdf98750dfdbfb4e72fad76ba8"
        }
    }))
    .unwrap();
    assert!(frame.properties.reason.is_none());

    // A system rejection (session deleted) carries a reason.
    let frame: EventQuestionRejected = serde_json::from_value(serde_json::json!({
        "id": "question-turn-3bbb6bf38cc83f8ac1ec6bad7ea1d26c:QuestionRejected",
        "type": "question.rejected",
        "properties": {
            "sessionID": "session-1796464980912-554a24",
            "requestID": "question-turn-3bbb6bf38cc83f8ac1ec6bad7ea1d26c",
            "reason": "session deleted"
        }
    }))
    .unwrap();
    assert_eq!(frame.properties.reason.as_deref(), Some("session deleted"));
}

/// The contract is closed and does not accept `null` for optional fields: a client built on
/// these types must be able to reject a server that sends either shape.
#[test]
fn the_wire_contract_rejects_unknown_fields_and_nulls() {
    let mut frame = asked_frame();
    frame["properties"]["unexpected"] = serde_json::json!(1);
    assert!(serde_json::from_value::<EventQuestionAsked>(frame).is_err());

    let mut frame = asked_frame();
    frame["properties"]["agent_name"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<EventQuestionAsked>(frame).is_err());
}
