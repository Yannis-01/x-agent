//! 父消息索引的语义：按会话记最近一条用户或工具结果消息，取不到时返回 `None`。

use super::*;

#[test]
fn notes_the_latest_parent_per_session() {
    let parents = ReplyParents::default();
    assert_eq!(parents.parent_for_assistant("s"), None);

    parents.note("s", "user-1");
    assert_eq!(parents.parent_for_assistant("s"), Some("user-1".into()));

    // 新的用户或工具结果消息取代旧的；其他会话不受影响。
    parents.note("s", "tool-2");
    assert_eq!(parents.parent_for_assistant("s"), Some("tool-2".into()));
    assert_eq!(parents.parent_for_assistant("other"), None);
}
