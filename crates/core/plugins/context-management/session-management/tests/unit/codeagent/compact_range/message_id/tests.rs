//! 消息 id 标签适配器的单元测试：`msg-N` 分配、拼到正文尾部、幂等、无正文块时的分支。

use super::*;
use crate::codeagent::compact_range::state::RangeState;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, MessageBlock, MessageHead, MessageHeadExt,
    MessageId,
};
use model_access_contracts::inference::{ContentBlock, Role};

fn conversation(id: &str, wrap: fn(ConversationMessage) -> Message) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "hello".to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    wrap(body)
}

fn adapter(content: MessageContent) -> AdapterMessage {
    AdapterMessage {
        role: Role::User,
        content,
    }
}

fn session() -> SessionId {
    SessionId::from("s1")
}

fn main() -> QuerySource {
    QuerySource("main".to_owned())
}

/// UT for 纯文本消息：`msg-1` 拼在尾部，前面留一个换行。
#[test]
fn appends_tag_to_text_message() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(Arc::clone(&state));
    let message = conversation("m1", Message::User);
    let mut adapted = adapter(MessageContent::Text("hello".to_owned()));

    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);

    assert_eq!(
        adapted.content,
        MessageContent::Text("hello\n<message-id>msg-1</message-id>".to_owned())
    );
    assert_eq!(
        state.resolve_hash(&session(), "msg-1"),
        Some(crate::codeagent::session::message_store::hash_message_id(
            "m1"
        ))
    );
}

/// UT for 多块消息：拼到最后一个正文块尾部，后面没有正文块时不动其它块。
#[test]
fn appends_tag_to_last_text_block() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(state);
    let message = conversation("m2", Message::Assistant);
    let mut adapted = adapter(MessageContent::Blocks(vec![
        ContentBlock::Text {
            text: "first".to_owned(),
            citations: None,
            cache_control: None,
        },
        ContentBlock::Thinking {
            thinking: "think".to_owned(),
            signature: None,
        },
        ContentBlock::Text {
            text: "last".to_owned(),
            citations: None,
            cache_control: None,
        },
    ]));

    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);

    assert!(matches!(
        &adapted.content,
        MessageContent::Blocks(blocks)
            if matches!(&blocks[0], ContentBlock::Text { text, .. } if text == "first")
                && matches!(&blocks[2], ContentBlock::Text { text, .. }
                    if text == "last\n<message-id>msg-1</message-id>")
    ));
}

/// UT for 幂等：同一条消息重复求值只追加一次标签，且标签复用同一 `msg-N`。
#[test]
fn does_not_duplicate_existing_tag() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(Arc::clone(&state));
    let message = conversation("m3", Message::User);
    let mut adapted = adapter(MessageContent::Text("hello".to_owned()));

    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);
    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);

    assert_eq!(
        adapted.content,
        MessageContent::Text("hello\n<message-id>msg-1</message-id>".to_owned())
    );
    assert_eq!(
        state.resolve_hash(&session(), "msg-1"),
        Some(crate::codeagent::session::message_store::hash_message_id(
            "m3"
        ))
    );
}

/// UT for assistant 无正文块：跳过，不在工具调用块之后追加文本。
#[test]
fn skips_assistant_without_text_block() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(Arc::clone(&state));
    let message = conversation("m4", Message::Assistant);
    let mut adapted = adapter(MessageContent::Blocks(vec![ContentBlock::ToolUse {
        id: "call-1".to_owned(),
        name: "Bash".to_owned(),
        input: serde_json::json!({}),
        caller: None,
        cache_control: None,
    }]));

    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);

    assert!(matches!(
        &adapted.content,
        MessageContent::Blocks(blocks)
            if blocks.len() == 1 && matches!(&blocks[0], ContentBlock::ToolUse { .. })
    ));
    // 没有注入位置的消息也不占编号：下一条可注入的消息仍然是 msg-1。
    assert_eq!(state.resolve_hash(&session(), "msg-1"), None);
}

/// UT for user 无正文块：补一个只含标签的合成文本块。
#[test]
fn adds_synthetic_text_block_for_user() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(state);
    let message = conversation("m5", Message::User);
    let mut adapted = adapter(MessageContent::Blocks(vec![ContentBlock::ToolResult {
        tool_use_id: "call-1".to_owned(),
        content: None,
        is_error: Some(false),
        cache_control: None,
    }]));

    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);

    assert!(matches!(
        &adapted.content,
        MessageContent::Blocks(blocks)
            if matches!(&blocks[1], ContentBlock::Text { text, .. }
                if text == "<message-id>msg-1</message-id>")
    ));
}

/// UT for 工具结果消息：不是 user/assistant 会话消息，不分配编号也不注入。
#[test]
fn skips_tool_messages() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(Arc::clone(&state));
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "result".to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId("m6".to_owned()),
        ..MessageHead::new()
    };
    let message = Message::Tool(body);
    let mut adapted = adapter(MessageContent::Text("result".to_owned()));

    adapter_impl.adapt(&session(), &main(), &message, &mut adapted);

    assert_eq!(adapted.content, MessageContent::Text("result".to_owned()));
    assert_eq!(state.resolve_hash(&session(), "msg-1"), None);
}

/// UT for 子代理：不注入标签也不占编号（与工具拒绝子代理一致）。
#[test]
fn skips_subagent_requests() {
    let state = Arc::new(RangeState::default());
    let adapter_impl = MessageIdAdapter::new(Arc::clone(&state));
    let message = conversation("m7", Message::User);
    let mut adapted = adapter(MessageContent::Text("hello".to_owned()));

    adapter_impl.adapt(
        &session(),
        &QuerySource("subagent".to_owned()),
        &message,
        &mut adapted,
    );

    assert_eq!(adapted.content, MessageContent::Text("hello".to_owned()));
    assert_eq!(state.resolve_hash(&session(), "msg-1"), None);
}
