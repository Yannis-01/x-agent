//! `post/session/get` 上补齐会话累计 token 用量的单元测试。

use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock,
};
use serde_json::json;

use super::sum_session_usage;

/// 带 API usage 的助手消息。
fn assistant_usage(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text { text: "ok".into() }]);
    body.usage = Some(NormalizedTokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: cache_write,
        cache_read_input_tokens: cache_read,
    });
    Message::Assistant(body)
}

/// 只有一段文本的用户消息。
fn user_text(text: &str) -> Message {
    Message::User(ConversationMessage::new(vec![MessageBlock::Text {
        text: text.into(),
    }]))
}

/// SDV for the session token totals.
/// # Brief
/// The totals are the sum of every assistant message's API usage; `reasoning` and `contextWindow`
/// have no source and stay absent. A session without any usage figure reports nothing at all rather
/// than zero, so callers can tell "unknown" from "no tokens".
#[test]
fn sums_the_assistant_usage_of_the_session() {
    let messages = vec![
        assistant_usage(10, 5, 3, 1),
        user_text("hi"),
        assistant_usage(20, 7, 0, 2),
    ];
    assert_eq!(
        sum_session_usage(&messages),
        Some(json!({
            "input": 30,
            "output": 12,
            "cache": { "read": 3, "write": 3 },
        }))
    );
}

/// SDV for a session without any usage figure.
/// # Brief
/// A transcript with no assistant usage reports nothing, so the response omits `tokens` instead of
/// claiming zero tokens were spent.
#[test]
fn reports_nothing_without_usage() {
    assert_eq!(sum_session_usage(&[user_text("hi")]), None);
    assert_eq!(sum_session_usage(&[]), None);
}
