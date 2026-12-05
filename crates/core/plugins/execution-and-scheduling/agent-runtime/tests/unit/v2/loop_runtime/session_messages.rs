use super::*;
use context_management_contracts::session::{MessageBlock, MessageKind, MessageRole};

/// 模型回复里一个已完成的正文块。
fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        citations: None,
        cache_control: None,
    }
}

/// 模型回复里一个已完成的思考块。
fn thinking(text: &str) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: text.into(),
        signature: None,
    }
}

/// 模型回复里一个已完成的工具调用块。
fn tool_use(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "read_file".into(),
        input: serde_json::json!({"path": "a.txt"}),
        caller: None,
        cache_control: None,
    }
}

/// 把消息块转成简写，便于核对内容和种类。
fn describe(message: &Message) -> Vec<String> {
    message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::Text(text) => format!("text:{text}"),
            MessageBlock::Thinking(text) => format!("thinking:{text}"),
            MessageBlock::ToolUse { id, name, input } => {
                format!("tool:{}:{name}:{input}", id.0)
            }
            other => format!("other:{other:?}"),
        })
        .collect()
}

#[test]
fn completed_text_block_becomes_an_assistant_text_message() {
    let message = block_message(&text("我来看一下")).expect("正文块应当生成消息");

    assert!(matches!(message.role, MessageRole::Assistant));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe(&message), ["text:我来看一下"]);
}

#[test]
fn completed_thinking_block_keeps_its_own_kind() {
    let message = block_message(&thinking("先查文件")).expect("思考块应当生成消息");

    assert!(matches!(message.role, MessageRole::Assistant));
    assert_eq!(describe(&message), ["thinking:先查文件"]);
}

#[test]
fn completed_tool_use_block_keeps_id_name_and_input() {
    let message = block_message(&tool_use("call_1")).expect("工具调用块应当生成消息");

    assert!(matches!(message.role, MessageRole::Assistant));
    assert_eq!(
        describe(&message),
        [r#"tool:call_1:read_file:{"path":"a.txt"}"#]
    );
}

#[test]
fn other_completed_blocks_are_not_written() {
    let result = ContentBlock::ToolResult {
        tool_use_id: "call_1".into(),
        content: None,
        is_error: None,
        cache_control: None,
    };

    assert!(block_message(&result).is_none());
}

#[test]
fn user_message_is_one_conversation_text_block() {
    let message = user_message("帮我看看这个文件");

    assert!(matches!(message.role, MessageRole::User));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe(&message), ["text:帮我看看这个文件"]);
}
