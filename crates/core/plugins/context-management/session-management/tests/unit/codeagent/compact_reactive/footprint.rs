//! 会话规模与当前轮定位的单元测试：真实消息与压缩产物的计数、当前轮取最后一条用户消息。

use super::*;
use context_management_contracts::session::{
    BoundaryMessage, ConversationMessage, ConversationMessageExt, MessageBlock, MessageHead,
    MessageHeadExt,
};

fn user(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "text".to_owned(),
    }]);
    body.head.id = MessageId(id.to_owned());
    Message::User(body)
}

fn assistant(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "text".to_owned(),
    }]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

fn boundary() -> Message {
    Message::CompactBoundary(BoundaryMessage {
        head: MessageHead::new(),
    })
}

fn summary(id: &str) -> Message {
    let mut message = user(id);
    message
        .head_mut()
        .meta
        .insert("isCompactSummary".to_owned(), serde_json::Value::Bool(true));
    message
}

/// UT for 规模统计：压缩边界与摘要计入压缩产物，其余计入真实消息。
#[test]
fn footprint_counts_real_messages_and_artifacts() {
    let messages = vec![
        boundary(),
        summary("s1"),
        user("u1"),
        assistant("a1"),
        summary("s2"),
    ];

    assert_eq!(
        footprint(&messages),
        Footprint {
            real: 2,
            artifacts: 3
        }
    );
}

/// UT for 压缩必须让规模变小：真实消息减少才算有进展，只多出摘要不算。
#[test]
fn footprint_orders_real_messages_before_artifacts() {
    assert!(
        Footprint {
            real: 1,
            artifacts: 9
        } < Footprint {
            real: 2,
            artifacts: 0
        }
    );
    assert!(
        Footprint {
            real: 1,
            artifacts: 2
        } > Footprint {
            real: 1,
            artifacts: 1
        }
    );
}

/// UT for 当前轮定位：取最后一条用户消息，摘要虽然也是 user 角色但不算。
#[test]
fn current_turn_is_the_last_real_user_message() {
    let messages = vec![
        boundary(),
        summary("s1"),
        user("u1"),
        assistant("a1"),
        user("u2"),
        assistant("a2"),
        summary("s2"),
    ];

    assert_eq!(current_turn(&messages), Some(MessageId("u2".to_owned())));
}

/// UT for 没有用户消息：只剩压缩产物的会话没有可保护的当前轮。
#[test]
fn current_turn_is_none_without_a_user_message() {
    assert_eq!(current_turn(&[]), None);
    assert_eq!(current_turn(&[boundary(), summary("s1")]), None);
}

/// UT for 压缩产物识别：边界与带摘要标记的消息是压缩产物，普通用户消息不是。
#[test]
fn artifacts_are_boundaries_and_summaries() {
    assert!(is_artifact(&boundary()));
    assert!(is_artifact(&summary("s1")));
    assert!(!is_artifact(&user("u1")));
    assert!(!is_artifact(&assistant("a1")));
}

/// UT for 裁剪预算：窗口的两成，至少 5 万 token；窗口未知或为零时只取下限。
#[test]
fn trim_budget_is_a_fifth_of_the_window_but_at_least_fifty_thousand() {
    assert_eq!(trim_budget(Some(1_000_000_u32)), 200_000_u64);
    assert_eq!(trim_budget(Some(200_000_u32)), MIN_TRIM_TOKENS);
    assert_eq!(trim_budget(Some(0_u32)), MIN_TRIM_TOKENS);
    assert_eq!(trim_budget(None), MIN_TRIM_TOKENS);
}
