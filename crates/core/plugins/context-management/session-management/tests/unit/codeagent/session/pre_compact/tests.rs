use super::*;
use crate::support;
use context_management_contracts::session::{Message, MessageBlock, MessageKind, MessageRole};

fn conversation(id: &str) -> Message {
    support::message(
        id,
        MessageRole::User,
        MessageKind::Conversation,
        vec![MessageBlock::Text(id.to_owned())],
    )
}

fn compact_boundary(id: &str) -> Message {
    support::message(
        id,
        MessageRole::System,
        MessageKind::CompactBoundary,
        Vec::new(),
    )
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message.id.0.as_str())
        .collect()
}

#[test]
fn no_compact_boundary_keeps_every_message() {
    let mut messages = vec![conversation("m1"), conversation("m2")];

    drop_pre_compact_messages(&mut messages);

    assert_eq!(ids(&messages), ["m1", "m2"]);
}

#[test]
fn drops_everything_before_the_last_compact_boundary_and_keeps_it() {
    let mut messages = vec![
        conversation("m1"),
        conversation("m2"),
        compact_boundary("cb1"),
        conversation("summary"),
        conversation("m3"),
    ];

    drop_pre_compact_messages(&mut messages);

    // 边界本身留在视图首位：它是「当前上下文起点」的标记，HTTP 投影不渲染 system 消息。
    assert_eq!(ids(&messages), ["cb1", "summary", "m3"]);
}

#[test]
fn the_last_boundary_wins() {
    let mut messages = vec![
        compact_boundary("cb1"),
        conversation("summary1"),
        conversation("m2"),
        compact_boundary("cb2"),
        conversation("summary2"),
    ];

    drop_pre_compact_messages(&mut messages);

    assert_eq!(ids(&messages), ["cb2", "summary2"]);
}

#[test]
fn boundary_at_the_front_changes_nothing() {
    let mut messages = vec![compact_boundary("cb1"), conversation("m1")];

    drop_pre_compact_messages(&mut messages);

    assert_eq!(ids(&messages), ["cb1", "m1"]);
}
