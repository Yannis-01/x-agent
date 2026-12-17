//! `trim` 的单元测试：裁剪范围、预算与占位文本。

use super::*;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::{ConversationMessage, ConversationMessageExt};
use serde_json::json;

/// 约 10 万 token 的结果：超过一次裁剪的预算，一次只裁一条。
const HUGE: usize = 400_000_usize;
const BUDGET: u64 = 50_000_u64;

fn user(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "问题".to_owned(),
    }]);
    body.head.id = MessageId(id.to_owned());
    Message::User(body)
}

fn assistant(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new(id.to_owned()),
        name: "Bash".to_owned(),
        input: json!({ "command": "ls" }),
    }]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

fn tool(id: &str, content: serde_json::Value) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::ToolResult {
        tool_use_id: ToolCallId::new(id.to_owned()),
        content,
        is_error: false,
    }]);
    body.head.id = MessageId(format!("{id}-result"));
    Message::Tool(body)
}

fn round(id: &str, content: serde_json::Value) -> Vec<Message> {
    vec![assistant(id), tool(id, content)]
}

fn huge() -> serde_json::Value {
    serde_json::Value::String("x".repeat(HUGE))
}

fn image() -> serde_json::Value {
    json!([
        { "type": "text", "text": "screenshot taken" },
        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } }
    ])
}

/// `[u0, 一轮 t0, 一轮 t1, 一轮 t2, 一轮 t3, u1, 一轮 t4, 一轮 t5]`，与集成测试同一形态。
fn history() -> Vec<Message> {
    let mut messages = vec![user("u0")];
    for id in ["t0", "t1", "t2", "t3"] {
        messages.extend(round(id, huge()));
    }
    messages.push(user("u1"));
    for id in ["t4", "t5"] {
        messages.extend(round(id, huge()));
    }
    messages
}

/// 各条工具结果的内容：占位文本原样，其他文本取前 12 个字符，数组内容记为 `[数组]`。
fn results(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| matches!(message, Message::Tool(_)))
        .map(|message| {
            let MessageBlock::ToolResult { content, .. } = &message.blocks()[0] else {
                panic!("tool message");
            };
            match content {
                serde_json::Value::String(text) if text == TRIMMED_RESULT_PLACEHOLDER => {
                    text.clone()
                }
                serde_json::Value::String(text) => text.chars().take(12).collect(),
                serde_json::Value::Array(_) => "[数组]".to_owned(),
                _ => String::new(),
            }
        })
        .collect()
}

fn huge_tokens() -> u64 {
    estimate_token_count_local(&"x".repeat(HUGE), None)
}

fn trim<'a>(
    messages: &[Message],
    before: Option<&'a MessageId>,
    keep_recent: usize,
) -> Option<Trimmed> {
    select_trim(messages, before, keep_recent, BUDGET)
}

/// 全部选中消息的统计。
fn report(trimmed: &Trimmed) -> TrimReport {
    trimmed
        .selections
        .iter()
        .fold(TrimReport::default(), |mut report, selection| {
            report.absorb(selection);
            report
        })
}

fn last_round() -> MessageId {
    MessageId("t5".to_owned())
}

/// 把裁剪选中的消息按标识写回，得到裁剪后的会话。
fn applied(messages: &[Message], trimmed: &Trimmed) -> Vec<Message> {
    messages
        .iter()
        .map(|message| {
            trimmed
                .selections
                .iter()
                .find(|selection| selection.message.head().id == message.head().id)
                .map_or_else(|| message.clone(), |selection| selection.message.clone())
        })
        .collect()
}

/// UT for 从旧到新裁剪且一次不超过预算：只把最旧的一条结果换成占位文本。
#[test]
fn trims_the_oldest_result_first_and_stops_at_the_budget() {
    let messages = history();

    let trimmed = trim(&messages, Some(&last_round()), 2_usize).unwrap();

    assert_eq!(
        results(&applied(&messages, &trimmed)),
        [
            TRIMMED_RESULT_PLACEHOLDER,
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
        ]
    );
    assert_eq!(
        report(&trimmed),
        TrimReport {
            results: 1_u32,
            images: 0_u32,
            freed_tokens: huge_tokens(),
        }
    );
}

/// UT for 最后一轮与最近两组结果保持原样：连裁三次后不再有可裁的结果。
#[test]
fn keeps_the_last_round_and_the_two_most_recent_results() {
    let mut messages = history();

    for _ in 0..3 {
        let trimmed = trim(&messages, Some(&last_round()), 2_usize).unwrap();
        messages = applied(&messages, &trimmed);
    }

    assert_eq!(
        results(&messages),
        [
            TRIMMED_RESULT_PLACEHOLDER,
            TRIMMED_RESULT_PLACEHOLDER,
            TRIMMED_RESULT_PLACEHOLDER,
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
        ]
    );
    assert!(trim(&messages, Some(&last_round()), 2_usize).is_none());
}

/// UT for 图片结果：整条结果换成占位文本，并按带图片的结果计数。
#[test]
fn replaces_image_results_and_counts_them() {
    let mut messages = history();
    messages[6] = tool("t2", image());
    let before = last_round();

    let first = trim(&messages, Some(&before), 2_usize).unwrap();
    let second = trim(&applied(&messages, &first), Some(&before), 2_usize).unwrap();
    let third = trim(
        &applied(&applied(&messages, &first), &second),
        Some(&before),
        2_usize,
    )
    .unwrap();

    assert_eq!(report(&third).images, 1_u32);
    assert_eq!(report(&third).results, 1_u32);
    let MessageBlock::ToolResult {
        tool_use_id,
        content,
        is_error,
    } = &third.selections[0].message.blocks()[0]
    else {
        panic!("the image result must be replaced in place");
    };
    assert_eq!(*tool_use_id, ToolCallId::new("t2".to_owned()));
    assert_eq!(content.as_str(), Some(TRIMMED_RESULT_PLACEHOLDER));
    assert!(!*is_error);
}

/// UT for 不值得裁的结果：短结果与已换成占位文本的结果保持原样。
#[test]
fn leaves_short_and_already_trimmed_results_alone() {
    let mut messages = vec![user("u0")];
    messages.extend(round("t0", json!("short")));
    messages.extend(round("t1", json!(TRIMMED_RESULT_PLACEHOLDER)));
    messages.extend(round("t2", huge()));

    let trimmed = trim(&messages, None, 0_usize).unwrap();

    assert_eq!(trimmed.selections.len(), 1);
    assert_eq!(trimmed.selections[0].message.head().id.0, "t2-result");
    assert_eq!(
        results(&applied(&messages, &trimmed))[..2],
        ["short", TRIMMED_RESULT_PLACEHOLDER]
    );
}

/// UT for 最后一轮不裁：它是本次重试要用的上下文。
#[test]
fn never_trims_the_last_round() {
    let mut messages = vec![user("u0")];
    messages.extend(round("t5", huge()));

    assert!(trim(&messages, Some(&last_round()), 0_usize).is_none());
}

/// UT for 数组里的长文本：按文本块与图片合计预估 token。
#[test]
fn counts_text_blocks_and_images_in_array_results() {
    let long = json!([
        { "type": "text", "text": "x".repeat(HUGE) },
        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } }
    ]);
    let mut messages = vec![user("u0")];
    messages.extend(round("t0", long));

    let trimmed = trim(&messages, None, 0_usize).unwrap();

    assert_eq!(
        report(&trimmed),
        TrimReport {
            results: 1_u32,
            images: 1_u32,
            freed_tokens: huge_tokens() + OPAQUE_MEDIA_TOKENS,
        }
    );
}
