//! `post/session/get` 上补齐会话累计 token 用量的接线测试：用量归 context，会话端点只负责派发
//! waterfall。

use context_management_contracts::session::service::SessionInfoGetEvent;

use super::*;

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

/// 经 `post/session/get` waterfall 得到补齐后的响应体。
async fn session_get(root: &Context, body: serde_json::Value) -> serde_json::Value {
    root.waterfall::<SessionInfoGetEvent, _, _>(body, |body| async move { Ok(body) })
        .await
        .expect("session get waterfall should not fail")
}

/// SDV for the session token totals on `post/session/get`.
/// # Brief
/// The context plugin fills `tokens` from the assistant usage in the transcript: the totals are the
/// sum of `input`, `output` and both cache channels, and `reasoning` / `contextWindow` stay absent
/// because nothing measures them.
#[tokio::test]
async fn session_get_carries_the_session_token_totals() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0");
    fake.register(&session);
    fake.set_messages(vec![
        assistant_usage(10, 5, 3, 2),
        assistant_usage(20, 7, 0, 1),
    ]);
    let (_runtime, root, _context) = mounted(Arc::clone(&fake)).await;

    let filled = session_get(&root, serde_json::json!({ "id": session.to_string() })).await;
    assert_eq!(
        filled["tokens"],
        serde_json::json!({
            "input": 30,
            "output": 12,
            "cache": { "read": 3, "write": 3 },
        })
    );
}

/// SDV for a response the context plugin must leave alone.
/// # Brief
/// A `tokens` value written by an earlier subscriber is kept, a session without any usage figure
/// omits the key instead of reporting zero, and a body without a session id is untouched.
#[tokio::test]
async fn session_get_keeps_a_filled_value_and_skips_unknown_usage() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0");
    fake.register(&session);
    let (_runtime, root, _context) = mounted(Arc::clone(&fake)).await;

    let filled = session_get(
        &root,
        serde_json::json!({ "id": session.to_string(), "tokens": { "input": 1 } }),
    )
    .await;
    assert_eq!(filled["tokens"], serde_json::json!({ "input": 1 }));

    let empty = session_get(&root, serde_json::json!({ "id": session.to_string() })).await;
    assert!(empty.get("tokens").is_none(), "{empty}");

    let bare = session_get(&root, serde_json::json!({ "title": "no id" })).await;
    assert!(bare.get("tokens").is_none(), "{bare}");
}
