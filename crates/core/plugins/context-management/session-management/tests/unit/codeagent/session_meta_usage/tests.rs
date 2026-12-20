use context_management_contracts::context::NormalizedTokenUsage;
use context_management_contracts::context::context_usage::ContextUsage;
use context_management_contracts::session::{
    AttachmentMessage, ConversationMessage, ConversationMessageExt, Message, MessageBlock,
    MessageHead, MessageHeadExt, MessageId,
};

use super::*;

fn head(id: &str) -> MessageHead {
    MessageHead {
        id: MessageId(id.into()),
        uuid: id.into(),
        ..MessageHead::new()
    }
}

fn user(id: &str, text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head = head(id);
    Message::User(body)
}

fn attachment(id: &str, subtype: &str) -> Message {
    Message::Attachment(AttachmentMessage {
        head: head(id),
        subtype: subtype.to_owned(),
        content: serde_json::json!("Today's date is now 2026-01-01."),
        part_kind: None,
    })
}

fn assistant_with_usage(id: &str, input: u64) -> Message {
    let mut body = ConversationMessage::new(Vec::new());
    body.head = head(id);
    body.usage = Some(NormalizedTokenUsage {
        input_tokens: input,
        output_tokens: 10,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    });
    Message::Assistant(body)
}

fn usage(input: u64, cache: u64) -> ContextUsage {
    ContextUsage {
        input_usage: input,
        output_usage: 10,
        cache_usage: cache,
        estimate_total_usage: input + cache + 10,
        context_window: 200_000,
    }
}

#[test]
fn first_turn_prompt_counts_only_the_single_conversation_message() {
    // 首轮可以带日期提醒附件：对话消息仍只有一条用户输入。
    let messages = vec![
        attachment("date", "date_change"),
        user("u1", "hello"),
        assistant_with_usage("a1", 1_000),
    ];
    let prompt = first_turn_prompt(&messages).expect("first turn");
    assert_eq!(prompt.len(), 2);
    assert!(matches!(prompt[0], Message::Attachment(_)));
    assert!(matches!(prompt[1], Message::User(_)));
}

#[test]
fn later_turns_do_not_update_static_usage() {
    let messages = vec![
        user("u1", "hello"),
        assistant_with_usage("a1", 1_000),
        user("u2", "again"),
        assistant_with_usage("a2", 1_200),
    ];
    assert!(first_turn_prompt(&messages).is_none());
}

#[test]
fn first_turn_prompt_excludes_thinking_split_of_the_same_response() {
    let messages = vec![
        attachment("date", "date_change"),
        user("u1", "hello"),
        assistant_with_usage("a1", 1_000),
        assistant_with_usage("a1", 1_000),
    ];
    // 两条 assistant 共用同一消息标识（流式 thinking/text 拆分），都算本轮回复。
    let prompt = first_turn_prompt(&messages).expect("first turn");
    assert_eq!(prompt.len(), 2);
    assert!(matches!(prompt[0], Message::Attachment(_)));
    assert!(matches!(prompt[1], Message::User(_)));
}

#[test]
fn static_usage_subtracts_prompt_estimate_from_full_input() {
    // full input = input_usage + cache_usage；静态 = 2000 + 300 - 500 = 1800。
    assert_eq!(static_usage_of(&usage(2_000, 300), 500), 1_800);
    // 估算大于真实输入时饱和为 0，不产生负数。
    assert_eq!(static_usage_of(&usage(100, 0), 500), 0);
}
