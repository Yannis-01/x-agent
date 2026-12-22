use context_management_contracts::ToolCallId;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock,
};

use super::{count_new_tool_uses, tool_use_ids};

fn assistant_with_tools(ids: &[&str]) -> Message {
    Message::Assistant(ConversationMessage::new(
        ids.iter()
            .map(|id| MessageBlock::ToolUse {
                id: ToolCallId::from((*id).to_owned()),
                name: "Read".into(),
                input: serde_json::json!({}),
            })
            .collect(),
    ))
}

#[test]
fn counts_only_tool_uses_added_after_fork() {
    let parent_history = vec![assistant_with_tools(&["p1", "p2"])];
    let child_messages = vec![
        assistant_with_tools(&["p1", "p2"]),
        assistant_with_tools(&["c1"]),
        assistant_with_tools(&["c2", "c3"]),
    ];
    let parent_ids = tool_use_ids(&parent_history);
    let child_ids = tool_use_ids(&child_messages);
    assert_eq!(count_new_tool_uses(&child_ids, &parent_ids), 3_u32);
}

#[test]
fn repeated_tool_ids_are_counted_once() {
    let messages = vec![
        assistant_with_tools(&["c1"]),
        assistant_with_tools(&["c1", "c2"]),
    ];
    let child_ids = tool_use_ids(&messages);
    assert_eq!(count_new_tool_uses(&child_ids, &Default::default()), 2_u32);
}
