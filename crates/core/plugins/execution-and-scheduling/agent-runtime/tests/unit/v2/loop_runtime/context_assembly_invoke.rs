use super::*;

fn tool_use(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "fast".into(),
        input: serde_json::json!({}),
        caller: None,
        cache_control: None,
    }
}

fn tool_result(id: &str) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.into(),
        content: Some(MessageContent::Text("actual output".into())),
        is_error: Some(false),
        cache_control: None,
    }
}

fn message(role: Role, content: MessageContent) -> AdapterMessage {
    AdapterMessage { role, content }
}

fn outline(messages: &[AdapterMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            let blocks = match &message.content {
                MessageContent::Text(text) => format!("text:{text}"),
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::ToolUse { id, .. } => format!("use:{id}"),
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content: Some(MessageContent::Text(text)),
                            is_error: Some(true),
                            ..
                        } if text == "tool outcome unknown" => {
                            format!("unknown:{tool_use_id}")
                        }
                        ContentBlock::ToolResult { tool_use_id, .. } => {
                            format!("result:{tool_use_id}")
                        }
                        _ => "other".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
            };
            format!("{:?}:{blocks}", message.role)
        })
        .collect()
}

/// UT for closing unanswered tool calls
///
/// # Brief
/// 1. 输入乱序结果、两个未闭合调用、孤儿结果、后续文本、重复调用和另一个乱序调用。
/// 2. 核对调用不丢失，未知结果邻接且按调用顺序排列；即使后续存在有效结果，较早的乱序结果也不保留。
#[test]
fn ut_close_incomplete_tools_preserves_order_and_boundaries() {
    let mut messages = vec![
        message(Role::User, MessageContent::Blocks(vec![tool_result("z")])),
        message(
            Role::Assistant,
            MessageContent::Blocks(vec![tool_use("a"), tool_use("b")]),
        ),
        message(
            Role::User,
            MessageContent::Blocks(vec![tool_result("orphan")]),
        ),
        message(Role::User, MessageContent::Text("next".into())),
        message(Role::Assistant, MessageContent::Blocks(vec![tool_use("a")])),
        message(Role::Assistant, MessageContent::Blocks(vec![tool_use("z")])),
        message(Role::User, MessageContent::Blocks(vec![tool_result("z")])),
    ];

    close_incomplete_tools(&mut messages);

    assert_eq!(
        outline(&messages),
        [
            "Assistant:use:a,use:b",
            "User:unknown:a,unknown:b",
            "User:text:next",
            "Assistant:use:a",
            "Assistant:use:z",
            "User:result:z",
        ]
    );
}

#[test]
fn assistant_tail_and_out_of_order_results_preserve_each_real_outcome_once() {
    let mut messages = vec![
        message(Role::Assistant, MessageContent::Blocks(vec![tool_use("a")])),
        message(Role::Assistant, MessageContent::Text("tail".into())),
        message(
            Role::Assistant,
            MessageContent::Blocks(vec![
                tool_use("b"),
                ContentBlock::Thinking {
                    thinking: "notes".into(),
                    signature: None,
                },
            ]),
        ),
        message(
            Role::User,
            MessageContent::Blocks(vec![
                tool_result("b"),
                tool_result("orphan"),
                tool_result("a"),
                tool_result("a"),
            ]),
        ),
    ];
    close_incomplete_tools(&mut messages);
    assert_eq!(
        outline(&messages),
        [
            "Assistant:use:a",
            "Assistant:text:tail",
            "Assistant:use:b,other",
            "User:result:b,result:a",
        ]
    );
}

#[test]
fn reused_id_in_a_later_turn_does_not_complete_an_earlier_call() {
    let mut messages = vec![
        message(Role::Assistant, MessageContent::Blocks(vec![tool_use("a")])),
        message(Role::User, MessageContent::Text("next".into())),
        message(Role::User, MessageContent::Blocks(vec![tool_result("a")])),
        message(Role::Assistant, MessageContent::Blocks(vec![tool_use("a")])),
        message(Role::User, MessageContent::Blocks(vec![tool_result("a")])),
    ];
    close_incomplete_tools(&mut messages);
    assert_eq!(
        outline(&messages),
        [
            "Assistant:use:a",
            "User:unknown:a",
            "User:text:next",
            "Assistant:use:a",
            "User:result:a",
        ]
    );
}
