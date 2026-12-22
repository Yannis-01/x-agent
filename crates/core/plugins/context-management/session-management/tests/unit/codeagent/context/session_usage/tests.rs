//! `post/session/get` 上补齐会话累计 token 用量的单元测试。

use std::sync::Mutex;

use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::service::{SessionViewLog, SessionViewSlot};
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, SessionError,
};
use serde_json::json;

use super::{sum_session_usage, sum_session_usage_from_view};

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

struct FakeView {
    slots: Vec<SessionViewSlot>,
    messages: Vec<Option<Message>>,
    loaded: Mutex<Vec<usize>>,
}

impl SessionViewLog for FakeView {
    fn len(&self) -> usize {
        self.slots.len()
    }

    fn slot(&self, index: usize) -> Result<Option<SessionViewSlot>, SessionError> {
        Ok(self.slots.get(index).copied())
    }

    fn message(&self, index: usize) -> Result<Option<Message>, SessionError> {
        self.loaded.lock().unwrap().push(index);
        Ok(self.messages.get(index).cloned().flatten())
    }
}

fn slot(is_user: bool, is_assistant: bool) -> SessionViewSlot {
    SessionViewSlot {
        message_id_hash: 0,
        is_user,
        is_assistant,
        assistant_has_text: is_assistant,
        empty_message_id: false,
    }
}

#[test]
fn view_log_summation_loads_only_assistant_slots() {
    let view = FakeView {
        slots: vec![slot(true, false), slot(false, true), slot(false, true)],
        messages: vec![
            Some(user_text("hi")),
            Some(assistant_usage(10, 5, 3, 1)),
            Some(assistant_usage(20, 7, 0, 2)),
        ],
        loaded: Mutex::new(Vec::new()),
    };
    assert_eq!(
        sum_session_usage_from_view(&view).unwrap(),
        Some(json!({
            "input": 30,
            "output": 12,
            "cache": { "read": 3, "write": 3 },
        }))
    );
    assert_eq!(*view.loaded.lock().unwrap(), vec![1, 2]);
}

#[test]
fn view_log_slot_error_is_reported() {
    struct BrokenView;
    impl SessionViewLog for BrokenView {
        fn len(&self) -> usize {
            1
        }

        fn slot(&self, _index: usize) -> Result<Option<SessionViewSlot>, SessionError> {
            Err(SessionError::Internal("metadata unavailable".into()))
        }

        fn message(&self, _index: usize) -> Result<Option<Message>, SessionError> {
            Ok(None)
        }
    }
    assert!(sum_session_usage_from_view(&BrokenView).is_err());
}
