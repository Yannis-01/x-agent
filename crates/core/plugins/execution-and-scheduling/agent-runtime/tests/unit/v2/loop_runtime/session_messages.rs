use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    LoopInput, LoopLimits, Prompt, ToolFailureKind, ToolResult, ToolResultData,
};
use context_management_contracts::session::{MessageBlock, MessageKind, MessageRole};

/// 写入会话时带上的消息标识，与内容块事件里的 `messageID` 相同。
const MESSAGE_ID: &str = "msg_3f9c1a7b2d4e";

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
    let message = block_message(&text("我来看一下"), MESSAGE_ID).expect("正文块应当生成消息");

    assert!(matches!(message.role, MessageRole::Assistant));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe(&message), ["text:我来看一下"]);
}

#[test]
fn completed_thinking_block_keeps_its_own_kind() {
    let message = block_message(&thinking("先查文件"), MESSAGE_ID).expect("思考块应当生成消息");

    assert!(matches!(message.role, MessageRole::Assistant));
    assert_eq!(describe(&message), ["thinking:先查文件"]);
}

#[test]
fn completed_tool_use_block_keeps_id_name_and_input() {
    let message = block_message(&tool_use("call_1"), MESSAGE_ID).expect("工具调用块应当生成消息");

    assert!(matches!(message.role, MessageRole::Assistant));
    assert_eq!(
        describe(&message),
        [r#"tool:call_1:read_file:{"path":"a.txt"}"#]
    );
}

/// 模型回复块写入会话的消息带有这次回复的消息标识，其余由会话服务补全的字段仍留空。
#[test]
fn model_reply_block_message_carries_the_message_id() {
    for block in [text("我来看一下"), thinking("先查文件"), tool_use("call_1")] {
        let message = block_message(&block, MESSAGE_ID).expect("模型回复块应当生成消息");

        assert_eq!(message.id.0, MESSAGE_ID, "消息 ID 应当与内容块事件里的一致");
        assert!(message.uuid.is_empty(), "UUID 仍由会话服务补全");
        assert!(message.timestamp.is_empty(), "时间戳仍由会话服务补全");
    }
}

#[test]
fn other_completed_blocks_are_not_written() {
    let result = ContentBlock::ToolResult {
        tool_use_id: "call_1".into(),
        content: None,
        is_error: None,
        cache_control: None,
    };

    assert!(block_message(&result, MESSAGE_ID).is_none());
}

/// 模型回复的用量只挂在一条消息上：缓存命中是输入的子集，写入时要从输入里拆出来单独记，
/// 否则上下文估算会把它算两次。
#[test]
fn model_reply_usage_splits_cached_input_out_of_input() {
    let block = text("我来看一下");
    let message = block_message(&block, MESSAGE_ID).expect("正文块应当生成消息");
    assert!(
        message.usage.is_none(),
        "内容块本身还没有用量：用量要等流结束才到"
    );

    let usage = ModelUsage {
        input_tokens: 100,
        output_tokens: 20,
        cached_input_tokens: 40,
        cost_micros: 0,
    };
    let message = with_usage(message, usage);
    let written = message.usage.expect("挂上用量后消息应当带着它");

    assert_eq!(written.input_tokens, 60, "输入只保留未命中缓存的部分");
    assert_eq!(written.cache_read_input_tokens, 40, "缓存命中单独记");
    assert_eq!(
        written.cache_creation_input_tokens, 0,
        "OpenAI 兼容协议没有缓存创建口径"
    );
    assert_eq!(written.output_tokens, 20);
}

/// 缓存命中多于输入时按 0 记，不产生回绕出来的巨大输入量。
#[test]
fn usage_never_subtracts_cached_input_below_zero() {
    let block = text("我来看一下");
    let message = block_message(&block, MESSAGE_ID).expect("正文块应当生成消息");
    let usage = ModelUsage {
        input_tokens: 10,
        output_tokens: 1,
        cached_input_tokens: 12,
        cost_micros: 0,
    };

    let written = with_usage(message, usage)
        .usage
        .expect("挂上用量后消息应当带着它");

    assert_eq!(written.input_tokens, 0);
    assert_eq!(written.cache_read_input_tokens, 12);
}

#[test]
fn user_message_is_one_conversation_text_block() {
    let message = user_message("帮我看看这个文件");

    assert!(matches!(message.role, MessageRole::User));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe(&message), ["text:帮我看看这个文件"]);
    assert!(
        message.id.0.is_empty(),
        "用户输入的消息 ID 仍由会话服务分配"
    );
}

#[test]
fn completed_tool_result_becomes_one_tool_message() {
    let message = tool_result_message("call_1", &ToolResult::Completed("file body".into()));

    assert!(matches!(message.role, MessageRole::Tool));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe_result(&message), [r#"call_1:"file body":false"#]);
}

#[test]
fn completed_result_with_business_error_is_marked_as_error() {
    // 命令以非零退出码结束时，工具层判定为业务错误；调用本身是完成的。
    let result = ToolResult::Completed(ToolResultData {
        content: "No output\nExit code 7".into(),
        structured: Some(serde_json::json!({"exit_code": 7})),
        truncated: false,
        is_error: true,
    });
    let message = tool_result_message("call_1", &result);

    assert_eq!(
        describe_result(&message),
        [r##"call_1:"No output\nExit code 7":true"##]
    );
}

#[test]
fn unsuccessful_tool_results_are_marked_as_error() {
    for result in [
        ToolResult::Rejected {
            reason: "tool is disabled".into(),
            code: None,
        },
        ToolResult::Failed {
            kind: ToolFailureKind::Unavailable,
            detail: "tool crashed".into(),
        },
        ToolResult::Cancelled,
        ToolResult::Skipped,
        ToolResult::OutcomeUnknown,
    ] {
        let message = tool_result_message("call_1", &result);

        assert!(
            matches!(
                describe_result(&message).as_slice(),
                [block] if block.starts_with("call_1:") && block.ends_with(":true")
            ),
            "{result:?} 应当写成出错的工具结果"
        );
    }
}

#[test]
fn results_without_text_use_a_fixed_description() {
    let expected = [
        (
            ToolResult::Cancelled,
            "The tool call was cancelled by the user before it completed. Any partial effects are unknown.",
        ),
        (ToolResult::Skipped, "tool call skipped"),
        (ToolResult::OutcomeUnknown, "tool outcome unknown"),
    ];

    for (result, text) in expected {
        let message = tool_result_message("call_1", &result);

        // `content` 是 JSON 值，字符串会带上 JSON 的引号。
        assert_eq!(
            describe_result(&message),
            [format!("call_1:\"{text}\":true")]
        );
    }
}

#[tokio::test]
async fn tool_results_are_not_written_without_a_session_service() {
    let calls = [tool_use("call_1")];
    let results = [ToolResult::Completed("first".into())];
    let mut ctx = LoopContext::for_test(
        LoopInput {
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: Default::default(),
        },
        LoopLimits::default(),
    );

    append_tool_results(&mut ctx, None, &calls, &results)
        .await
        .expect("没有会话服务时不写入，也不算失败");
}

/// 终止说明是一条合成的用户消息：会落盘、不推送给客户端，并带有 `agentInterrupted` 标记。
#[test]
fn interruption_notice_is_a_muted_synthetic_user_message() {
    let message = interruption_message();

    assert!(matches!(message.role, MessageRole::User));
    assert!(matches!(message.kind, MessageKind::Conversation));
    assert_eq!(describe(&message), ["text:[Request interrupted by user]"]);
    assert!(
        message.synthesized,
        "it is written by the loop, not typed by the user"
    );
    assert!(
        message.is_persist,
        "the next request after a restart still sees it"
    );
    assert!(
        message.is_mute,
        "the session service does not announce it to clients"
    );
    assert_eq!(
        message.meta.get("agentInterrupted"),
        Some(&serde_json::json!("user"))
    );
    assert!(
        message.id.0.is_empty(),
        "the session service assigns the ID"
    );
}

/// 把工具结果消息的各块转成简写，便于核对内容和种类。
fn describe_result(message: &Message) -> Vec<String> {
    message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => format!("{}:{content}:{is_error}", tool_use_id.0),
            other => format!("other:{other:?}"),
        })
        .collect()
}
