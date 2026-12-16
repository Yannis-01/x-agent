//! 引用状态的单元测试：按出现顺序编号、重建不覆盖旧标签、关闭后移除。

use super::*;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, MessageBlock, MessageHead, MessageHeadExt,
};

fn conversation(id: &str, wrap: fn(ConversationMessage) -> Message) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "t".to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    wrap(body)
}

fn message_id(id: &str) -> MessageId {
    MessageId(id.to_owned())
}

/// UT for 分配：首次分配从 `msg-1` 起递增，同一标识复用同一标签。
#[test]
fn assigns_in_order_and_reuses_labels() {
    let state = RangeState::default();
    let session = SessionId::from("s1");

    assert_eq!(
        state.assign(&session, &message_id("m1")),
        Some("msg-1".to_owned())
    );
    assert_eq!(
        state.assign(&session, &message_id("m2")),
        Some("msg-2".to_owned())
    );
    assert_eq!(
        state.assign(&session, &message_id("m1")),
        Some("msg-1".to_owned())
    );
    assert_eq!(state.resolve(&session, "msg-2"), Some(message_id("m2")));
}

/// UT for 重建：按当前消息顺序补齐映射，已有标签不变；非 user/assistant 消息不占编号。
#[test]
fn rebuild_keeps_existing_labels_and_skips_tool_messages() {
    let state = RangeState::default();
    let session = SessionId::from("s1");
    let _ = state.assign(&session, &message_id("m2"));

    state.rebuild(
        &session,
        &[
            conversation("m1", Message::User),
            conversation("tool", Message::Tool),
            conversation("m2", Message::Assistant),
            conversation("m3", Message::User),
        ],
    );

    assert_eq!(state.resolve(&session, "msg-1"), Some(message_id("m2")));
    assert_eq!(state.resolve(&session, "msg-2"), Some(message_id("m1")));
    assert_eq!(state.resolve(&session, "msg-3"), Some(message_id("m3")));
    // 工具结果消息没有编号。
    assert_eq!(state.resolve(&session, "msg-4"), None);
}

/// UT for 空标识：不分配、不占号。
#[test]
fn empty_message_id_is_not_assigned() {
    let state = RangeState::default();
    let session = SessionId::from("s1");

    assert_eq!(state.assign(&session, &message_id("")), None);
    assert_eq!(state.resolve(&session, "msg-1"), None);
}

/// UT for 会话隔离：不同会话独立编号；关闭一个会话不影响另一个。
#[test]
fn sessions_are_isolated_and_removed_on_close() {
    let state = RangeState::default();
    let first = SessionId::from("s1");
    let second = SessionId::from("s2");

    assert_eq!(
        state.assign(&first, &message_id("a")),
        Some("msg-1".to_owned())
    );
    assert_eq!(
        state.assign(&second, &message_id("b")),
        Some("msg-1".to_owned())
    );
    state.remove(&first);
    assert_eq!(state.resolve(&first, "msg-1"), None);
    assert_eq!(state.resolve(&second, "msg-1"), Some(message_id("b")));
}

/// UT for 关闭标记：关闭后旧请求不能再建表；重建（会话重新可用）后恢复分配。
#[test]
fn closed_session_rejects_assign_until_rebuilt() {
    let state = RangeState::default();
    let session = SessionId::from("s1");
    let _ = state.assign(&session, &message_id("m1"));
    state.remove(&session);

    // 关闭前取得的旧请求继续分配：拒绝，不重新建表。
    assert_eq!(state.assign(&session, &message_id("m2")), None);
    assert_eq!(state.resolve(&session, "msg-1"), None);

    // 重建解除关闭标记：按新视图重新编号。
    state.rebuild(&session, &[conversation("m3", Message::User)]);
    assert_eq!(
        state.assign(&session, &message_id("m4")),
        Some("msg-2".to_owned())
    );
}
