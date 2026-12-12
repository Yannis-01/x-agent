use super::*;
use context_management_contracts::session::MessageExt;

/// 追加输入是一条合成的用户消息：落盘、静音，并带有提出续推的来源。
#[test]
fn continuation_input_is_a_muted_synthetic_user_message() {
    let message = continuation_message("answer part two", "hook");
    let Message::User(body) = &message else {
        panic!("the continuation input is a user message: {message:?}");
    };

    assert!(matches!(
        body.content.as_slice(),
        [MessageBlock::Text { text }] if text == "answer part two"
    ));
    assert!(
        body.synthesized,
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
        message.head().meta.get("agentContinuation"),
        Some(&serde_json::json!("hook"))
    );
}

/// 来源为空时不写 `agentContinuation` 这个键。
#[test]
fn continuation_input_without_a_source_has_no_marker() {
    let message = continuation_message("go on", "");
    assert!(!message.head().meta.contains_key("agentContinuation"));
}

/// 没有设置或只包含空白的追加输入视为没有附带输入。
#[test]
fn blank_continuation_input_is_ignored() {
    assert!(!has_continuation_input(None));
    assert!(!has_continuation_input(Some("")));
    assert!(!has_continuation_input(Some("   \n\t")));
    assert!(has_continuation_input(Some("answer part two")));
}
