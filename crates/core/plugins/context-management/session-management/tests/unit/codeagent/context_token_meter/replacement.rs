use context_management_contracts::context::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::{
    BoundaryMessage, ConversationMessage, ConversationMessageExt, Message, MessageBlock,
    MessageExt, MessageHead, MessageHeadExt, MessageId,
};
use core_contracts::{ModelRef, SessionId};

use super::*;
use crate::codeagent::context_token_meter::ContextTokenMeter;

fn model() -> ModelRef {
    ModelRef {
        provider_id: Some("test".into()),
        model_id: "glm-4-9b-chat".into(),
    }
}

fn session() -> SessionId {
    SessionId::from("session")
}

fn head(id: &str, timestamp: &str) -> MessageHead {
    MessageHead {
        id: MessageId(id.into()),
        uuid: id.into(),
        timestamp: timestamp.into(),
        ..MessageHead::new()
    }
}

fn user_text(id: &str, timestamp: &str, chars: usize) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "x".repeat(chars),
    }]);
    body.head = head(id, timestamp);
    Message::User(body)
}

fn assistant_usage(id: &str, timestamp: &str, input: u64, output: u64) -> Message {
    let mut body = ConversationMessage::new(Vec::new());
    body.head = head(id, timestamp);
    body.usage = Some(NormalizedTokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    });
    Message::Assistant(body)
}

fn boundary(timestamp: &str) -> Message {
    Message::CompactBoundary(BoundaryMessage {
        head: head("boundary", timestamp),
    })
}

fn summary(timestamp: &str) -> Message {
    user_text("summary", timestamp, 400)
}

fn meter() -> ContextTokenMeterService {
    ContextTokenMeterService {
        api: Box::new(ContextTokenMeter::without_tokenizer()),
    }
}

fn meta_u64(message: &Message, key: &str) -> Option<u64> {
    message
        .head()
        .meta
        .get(key)
        .and_then(|value| value.get("input_tokens"))
        .and_then(serde_json::Value::as_u64)
        .or_else(|| {
            message
                .head()
                .meta
                .get(key)
                .and_then(serde_json::Value::as_u64)
        })
}

#[test]
fn full_compaction_uses_static_usage_plus_summary_output_tokens() {
    let old = vec![
        user_text("u1", "2026-01-01T00:00:00Z", 400),
        assistant_usage("a1", "2026-01-01T00:00:01Z", 1_000, 50),
    ];
    let mut replacement = vec![
        boundary("2026-01-01T00:01:00Z"),
        summary("2026-01-01T00:01:00Z"),
    ];
    let input = ReplacementInput {
        session_id: &session(),
        old_messages: &old,
        range: (0, 1),
        summary_output_tokens: Some(80),
        model: &model(),
        tools: &[],
        static_usage: Some(200),
    };
    let accounting =
        apply_replacement_accounting(&input, &meter(), &mut replacement).expect("accounting");
    assert_eq!(accounting.pre_tokens, 1_000);
    // static 200 + summary output 80。
    assert_eq!(accounting.post_tokens, 280);
    assert_eq!(meta_u64(&replacement[1], "usageAnchor"), Some(280));
    assert_eq!(
        replacement[1]
            .head()
            .meta
            .get("usageAnchorOnly")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert!(!replacement[1].head().meta.contains_key("usageDelta"));
}

#[test]
fn partial_compaction_adjusts_tail_anchor_when_replaced_side_is_smaller() {
    let old = vec![
        user_text("u0", "2026-01-01T00:00:00Z", 400),
        user_text("u1", "2026-01-01T00:00:01Z", 400),
        assistant_usage("a1", "2026-01-01T00:00:02Z", 1_000, 50),
        assistant_usage("a2", "2026-01-01T00:00:03Z", 1_100, 60),
        user_text("u2", "2026-01-01T00:00:04Z", 400),
    ];
    let mut replacement = vec![
        boundary("2026-01-01T00:01:00Z"),
        summary("2026-01-01T00:01:00Z"),
    ];
    let input = ReplacementInput {
        session_id: &session(),
        old_messages: &old,
        range: (1, 1),
        summary_output_tokens: Some(50),
        model: &model(),
        tools: &[],
        static_usage: None,
    };
    let accounting =
        apply_replacement_accounting(&input, &meter(), &mut replacement).expect("accounting");
    // 旧视图：最新锚点 a2 输入 1100 + 追加 u2 估算 100 = 1200。
    assert_eq!(accounting.pre_tokens, 1_200);
    // 替换后：摘要锚点在 1050（prefix 1000 + summary 50），尾部 a2 锚点按 -50 修正为 1050，
    // 再追加 u2 估算 100 -> 1150。
    assert_eq!(accounting.post_tokens, 1_150);
    assert_eq!(meta_u64(&replacement[1], "usageAnchor"), Some(1_050));
    assert_eq!(
        replacement[1]
            .head()
            .meta
            .get("usageDelta")
            .and_then(serde_json::Value::as_i64),
        Some(-50)
    );
    assert!(!replacement[1].head().meta.contains_key("usageAnchorOnly"));
}

#[test]
fn partial_compaction_prefers_summary_anchor_when_tail_is_smaller() {
    let old = vec![
        user_text("u0", "2026-01-01T00:00:00Z", 400),
        user_text("u1", "2026-01-01T00:00:01Z", 800),
        assistant_usage("a1", "2026-01-01T00:00:02Z", 1_000, 50),
        assistant_usage("a2", "2026-01-01T00:00:03Z", 1_100, 60),
        user_text("u2", "2026-01-01T00:00:04Z", 400),
    ];
    let mut replacement = vec![
        boundary("2026-01-01T00:01:00Z"),
        summary("2026-01-01T00:01:00Z"),
    ];
    let input = ReplacementInput {
        session_id: &session(),
        old_messages: &old,
        range: (1, 2),
        summary_output_tokens: None,
        model: &model(),
        tools: &[],
        static_usage: None,
    };
    let accounting =
        apply_replacement_accounting(&input, &meter(), &mut replacement).expect("accounting");
    // 旧视图 1200；被替换区间估算 200 + a1(0)，尾部估算 100，选择摘要锚点。
    assert_eq!(accounting.pre_tokens, 1_200);
    // 静态估算 = 1200 - (100+200+0+0+100)=800；prefix 到区间前 = 800+100=900；
    // 摘要锚点 = 900+100=1000，再追加尾部 m3+m4 估算 100 -> 1100。
    assert_eq!(accounting.post_tokens, 1_100);
    assert_eq!(meta_u64(&replacement[1], "usageAnchor"), Some(1_000));
    assert_eq!(
        replacement[1]
            .head()
            .meta
            .get("usageAnchorOnly")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert!(!replacement[1].head().meta.contains_key("usageDelta"));
}
