use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, ToolFailureKind, ToolResult, ToolResultData,
};
use context_management_contracts::session::MessageBlock;
use context_management_contracts::session::MessageExt;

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
        .blocks()
        .iter()
        .map(|block| match block {
            MessageBlock::Text { text } => format!("text:{text}"),
            MessageBlock::Thinking { thinking: text } => format!("thinking:{text}"),
            MessageBlock::ToolUse { id, name, input } => {
                format!("tool:{}:{name}:{input}", id.as_str())
            }
            other => format!("other:{other:?}"),
        })
        .collect()
}

#[test]
fn completed_text_block_becomes_an_assistant_text_message() {
    let message = block_message(&text("我来看一下"), MESSAGE_ID).expect("正文块应当生成消息");

    assert!(matches!(message, Message::Assistant(_)));
    assert_eq!(describe(&message), ["text:我来看一下"]);
}

#[test]
fn completed_thinking_block_keeps_its_own_kind() {
    let message = block_message(&thinking("先查文件"), MESSAGE_ID).expect("思考块应当生成消息");

    assert!(matches!(message, Message::Assistant(_)));
    assert_eq!(describe(&message), ["thinking:先查文件"]);
}

#[test]
fn completed_tool_use_block_keeps_id_name_and_input() {
    let message = block_message(&tool_use("call_1"), MESSAGE_ID).expect("工具调用块应当生成消息");

    assert!(matches!(message, Message::Assistant(_)));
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

        assert_eq!(
            message.head().id.0,
            MESSAGE_ID,
            "消息 ID 应当与内容块事件里的一致"
        );
        assert!(message.head().uuid.is_empty(), "UUID 仍由会话服务补全");
        assert!(
            message.head().timestamp.is_empty(),
            "时间戳仍由会话服务补全"
        );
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
        message
            .conversation()
            .is_none_or(|body| body.usage.is_none()),
        "内容块本身还没有用量：用量要等流结束才到"
    );

    let usage = ModelUsage {
        input_tokens: 100,
        output_tokens: 20,
        cached_input_tokens: 40,
        cost_micros: 0,
    };
    let message = with_usage(message, usage);
    let written = message
        .conversation()
        .and_then(|body| body.usage.clone())
        .expect("挂上用量后消息应当带着它");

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
        .conversation()
        .and_then(|body| body.usage.clone())
        .expect("挂上用量后消息应当带着它");

    assert_eq!(written.input_tokens, 0);
    assert_eq!(written.cache_read_input_tokens, 12);
}

#[test]
fn user_origin_input_is_one_plain_conversation_text_block() {
    let message = user_message("帮我看看这个文件", &InputOrigin::User);

    assert!(matches!(message, Message::User(_)));
    assert_eq!(describe(&message), ["text:帮我看看这个文件"]);
    let body = message.conversation().expect("a user message has a body");
    assert!(!body.synthesized, "用户自己输入的消息不是合成的");
    assert_eq!(
        body.head
            .meta
            .get("isUserPrompt")
            .and_then(|value| value.as_bool()),
        Some(true),
        "用户来源的消息带用户提示标记，实际为 {:?}",
        body.head.meta
    );
    assert!(
        message.head().id.0.is_empty(),
        "用户输入的消息 ID 仍由会话服务分配"
    );
}

/// 系统来源的输入仍然是一条用户消息，模型照常看得到；`synthesized` 和三个 `meta` 键
/// 供客户端与导出工具识别它不是用户输入的。
#[test]
fn system_origin_input_is_a_synthesized_user_message_with_origin_markers() {
    let origin = InputOrigin::System {
        plugin: "goal".into(),
        kind: "continuation".into(),
    };
    let message = user_message("继续推进目标", &origin);

    assert!(matches!(message, Message::User(_)));
    assert_eq!(describe(&message), ["text:继续推进目标"]);
    let body = message.conversation().expect("a user message has a body");
    assert!(body.synthesized, "插件生成的输入不是用户输入的");
    assert_eq!(
        body.head.meta.get("inputOrigin"),
        Some(&serde_json::json!("system"))
    );
    assert_eq!(
        body.head.meta.get("inputPlugin"),
        Some(&serde_json::json!("goal"))
    );
    assert_eq!(
        body.head.meta.get("inputKind"),
        Some(&serde_json::json!("continuation"))
    );
    assert_eq!(
        body.head.meta.len(),
        3,
        "来源标记只有这三个键，实际为 {:?}",
        body.head.meta
    );
    assert!(
        message.head().id.0.is_empty(),
        "系统来源的消息 ID 同样由会话服务分配"
    );
}

/// 系统来源的标记取自来源本身：换一个插件和类别，标记随之变化。
#[test]
fn system_origin_markers_follow_the_origin() {
    let origin = InputOrigin::System {
        plugin: "plans".into(),
        kind: "retry".into(),
    };

    let message = user_message("再试一次", &origin);

    let body = message.conversation().expect("a user message has a body");
    assert_eq!(
        body.head.meta.get("inputPlugin"),
        Some(&serde_json::json!("plans"))
    );
    assert_eq!(
        body.head.meta.get("inputKind"),
        Some(&serde_json::json!("retry"))
    );
}

#[test]
fn completed_tool_result_becomes_one_tool_message() {
    let message = tool_result_message("call_1", &ToolResult::Completed("file body".into()));

    assert!(matches!(message, Message::Tool(_)));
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

// 上游把会话服务定为 Loop 必需依赖后，“没有会话服务时工具结果不写入也不算失败”
// 的用例不再成立：缺会话服务在写入用户输入处即失败，不会走到工具结果写入。

/// 终止说明是一条合成的用户消息：会落盘、不推送给客户端，并带有 `agentInterrupted` 标记。
#[test]
fn interruption_notice_is_a_muted_synthetic_user_message() {
    let message = interruption_message();

    assert!(matches!(message, Message::User(_)));
    assert_eq!(describe(&message), ["text:[Request interrupted by user]"]);
    assert!(
        matches!(&message, Message::User(body) if body.synthesized),
        "it is written by the loop, not typed by the user"
    );
    assert!(
        message.head().is_persist,
        "the next request after a restart still sees it"
    );
    assert!(
        message.head().is_mute,
        "the session service does not announce it to clients"
    );
    assert_eq!(
        message.head().meta.get("agentInterrupted"),
        Some(&serde_json::json!("user"))
    );
    assert!(
        message.head().id.0.is_empty(),
        "the session service assigns the ID"
    );
}

/// 终止说明不是输入：除了 `agentInterrupted` 之外不带任何标记，尤其不带系统来源的三个键。
#[test]
fn interruption_notice_carries_no_input_origin_markers() {
    let message = interruption_message();
    let body = message.conversation().expect("a notice is a user message");

    assert_eq!(
        body.head.meta.keys().collect::<Vec<_>>(),
        ["agentInterrupted"],
        "终止说明只带 agentInterrupted 一个标记，实际为 {:?}",
        body.head.meta
    );
    for key in ["inputOrigin", "inputPlugin", "inputKind"] {
        assert!(
            !body.head.meta.contains_key(key),
            "终止说明不是输入，不应带 {key}"
        );
    }
}

/// 把工具结果消息的各块转成简写，便于核对内容和种类。
fn describe_result(message: &Message) -> Vec<String> {
    message
        .blocks()
        .iter()
        .map(|block| match block {
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => format!("{}:{content}:{is_error}", tool_use_id.as_str()),
            other => format!("other:{other:?}"),
        })
        .collect()
}

/// 用户输入消息沿用受理编号：受理回执把它作为 `message_id` 交给客户端。
#[test]
fn input_message_keeps_the_submission_id_so_clients_can_attribute_replies() {
    let message = input_message("帮我看看这个文件", &InputOrigin::User, "runtime-1-i1-s1");

    assert_eq!(message.head().id.0, "runtime-1-i1-s1");
    assert!(matches!(
        message.blocks(),
        [MessageBlock::Text { text }] if text == "帮我看看这个文件"
    ));
}

#[test]
fn recovery_receipt_requires_a_persistent_unique_success_for_every_tool_in_a_batch() {
    let mut messages = vec![input_message("inspect", &InputOrigin::User, "submission")];
    messages[0].head_mut().uuid = "input".to_owned();
    let before = turn_receipt(&messages, "input").unwrap().0;
    for index in 0..64 {
        let mut m = block_message(&tool_use(&format!("call-{index}")), MESSAGE_ID).unwrap();
        m.head_mut().uuid = format!("assistant-{index}");
        messages.push(m);
    }
    for index in (0..64).rev() {
        assert!(turn_receipt(&messages, "input").is_none());
        let mut m = tool_result_message(
            &format!("call-{index}"),
            &ToolResult::Completed("ok".into()),
        );
        m.head_mut().uuid = format!("result-{index}");
        messages.push(m);
    }
    let (after, calls) = turn_receipt(&messages, "input").unwrap();
    assert_ne!(before, after);
    assert_eq!(calls.len(), 64);
    messages.push(messages.last().unwrap().clone());
    assert!(turn_receipt(&messages, "input").is_none());
    messages.pop();
    messages[1].head_mut().is_persist = false;
    assert!(turn_receipt(&messages, "input").is_none());
    messages[1].head_mut().is_persist = true;
    messages.push(input_message("new input", &InputOrigin::User, "another"));
    assert!(turn_receipt(&messages, "input").is_none());
}

#[test]
fn changes_to_a_context_attachment_invalidate_the_saved_digest() {
    use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
    let mut user = input_message("inspect", &InputOrigin::User, "submission");
    user.head_mut().uuid = "user".into();
    let mut date = AttachmentMessage::text("date", "Monday".to_owned());
    date.head.uuid = "date".into();
    let before = turn_receipt(&[user.clone(), Message::Attachment(date.clone())], "user").unwrap();
    date.content = serde_json::json!("Tuesday");
    let after = turn_receipt(&[user, Message::Attachment(date)], "user").unwrap();
    assert_ne!(before.0, after.0);
}

#[test]
fn approval_resume_requires_exactly_one_durable_trailing_tool_call() {
    use crate::v2::loop_runtime::recovery::approval::pending_call;
    let mut input = input_message("inspect", &InputOrigin::User, "submission");
    input.head_mut().uuid = "start".into();
    let mut first = block_message(&tool_use("first"), MESSAGE_ID).unwrap();
    first.head_mut().uuid = "one".into();
    let mut second = block_message(&tool_use("second"), MESSAGE_ID).unwrap();
    second.head_mut().uuid = "two".into();
    let mut intro = block_message(&thinking("plan"), MESSAGE_ID).unwrap();
    intro.head_mut().uuid = "intro".into();
    let mut explanation = block_message(&text("explain"), MESSAGE_ID).unwrap();
    explanation.head_mut().uuid = "tail".into();
    let mut messages = vec![input, intro, first.clone(), explanation];
    assert!(pending_call(&messages, "start").is_some());
    messages.pop();
    assert!(pending_call(&messages, "start").is_some());
    assert!(pending_call(&messages, "wrong").is_none());
    messages.push(second.clone());
    assert!(pending_call(&messages, "start").is_none());
    messages.pop();
    let mut result = tool_result_message("first", &ToolResult::Completed("ok".into()));
    result.head_mut().uuid = "result".into();
    messages.push(result);
    messages.push(first);
    assert!(pending_call(&messages, "start").is_none());
    messages.pop();
    messages.push(second);
    assert!(pending_call(&messages, "start").is_some());
    messages.last_mut().unwrap().head_mut().is_persist = false;
    assert!(pending_call(&messages, "start").is_none());
}
