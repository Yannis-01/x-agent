//! SDV for experience prefetch gating, error signatures and attachment shaping.
use std::collections::BTreeMap;

use codeagent_plugin_memory_management::memory_experience::{
    ATTACHMENT_RELEVANT_EXPERIENCES, PreprocessedQuery, derive_last_error_signature,
    is_greeting_query, is_non_technical_query, parse_recall_v2_flag,
    relevant_experiences_attachment, should_prefetch_experience,
};
use context_management_contracts::memory::{
    ExperienceDocument, RankedExperience, RetrievalResult, RetrieveExitReason,
};
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageHeadExt, MessageId,
};

fn tool_message(content: serde_json::Value, is_error: bool) -> Message {
    Message::Tool(ConversationMessage {
        head: MessageHead {
            id: MessageId("tool-1".into()),
            uuid: "tool-1".into(),
            ..MessageHead::new()
        },
        subtype: None,
        content: vec![MessageBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content,
            is_error,
        }],
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    })
}

#[test]
fn recall_v2_flag_and_gate_chain() {
    assert!(parse_recall_v2_flag(Some("on")));
    assert!(parse_recall_v2_flag(Some("1")));
    assert!(parse_recall_v2_flag(Some("TRUE")));
    assert!(!parse_recall_v2_flag(Some("off")));
    assert!(!parse_recall_v2_flag(None));

    assert!(is_greeting_query("你好！"));
    assert!(!is_greeting_query("请帮我排查 Rust 编译错误"));
    assert!(is_non_technical_query("你好"));
    assert!(is_non_technical_query("how to"));
    assert!(!is_non_technical_query("请帮我排查 Rust 编译错误"));
    assert!(!is_non_technical_query("how to optimize rust performance"));

    assert!(should_prefetch_experience(
        "main",
        "请帮我排查 Rust 编译错误",
        true,
        true
    ));
    assert!(should_prefetch_experience(
        "sdk",
        "rust memory leak debug",
        true,
        true
    ));
    assert!(!should_prefetch_experience(
        "main",
        "请帮我排查 Rust 编译错误",
        false,
        true
    ));
    assert!(!should_prefetch_experience(
        "main",
        "请帮我排查 Rust 编译错误",
        true,
        false
    ));
    assert!(!should_prefetch_experience(
        "subagent",
        "请帮我排查 Rust 编译错误",
        true,
        true
    ));
    assert!(!should_prefetch_experience("main", "你好", true, true));
    assert!(!should_prefetch_experience("main", "hi", true, true));
    assert!(!should_prefetch_experience("main", "how to", true, true));
    assert!(!should_prefetch_experience("main", "test", true, true));
    assert!(should_prefetch_experience("main", "test bug", true, true));
}

#[test]
fn derives_error_signatures_from_tool_results() {
    let error = tool_message(
        serde_json::json!({"message": "ERR_404 failed to load"}),
        true,
    );
    assert_eq!(
        derive_last_error_signature(&[error]).as_deref(),
        Some("err_404")
    );

    let flag = tool_message(
        serde_json::json!("command failed: --stacktrace missing"),
        true,
    );
    assert_eq!(
        derive_last_error_signature(&[flag]).as_deref(),
        Some("--stacktrace")
    );

    let exit = tool_message(
        serde_json::json!({"exitCode": 2_i64, "output": "boom"}),
        false,
    );
    assert_eq!(
        derive_last_error_signature(&[exit]).as_deref(),
        Some("boom")
    );

    let ok = tool_message(serde_json::json!("all good"), false);
    assert!(derive_last_error_signature(&[ok]).is_none());
}

#[test]
fn builds_relevant_experiences_attachment() {
    let result = RetrievalResult {
        experiences: vec![RankedExperience {
            experience: ExperienceDocument {
                filename: "experience_a.md".into(),
                content: "## 做法\nDo the thing\n".into(),
            },
            score: 10.0_f64,
            guidance_summary: "Do the thing".into(),
            sections: Some(vec![
                context_management_contracts::memory::RelevantSection {
                    heading: "做法".into(),
                    content: "Do the thing".into(),
                },
            ]),
        }],
        is_empty: false,
        exit_reason: RetrieveExitReason::Success,
        stage1_candidates: 1_usize,
    };
    let attachment = relevant_experiences_attachment(&result, true).unwrap();
    assert_eq!(attachment.subtype, ATTACHMENT_RELEVANT_EXPERIENCES);
    let text = attachment.content.as_str().unwrap();
    assert!(text.contains("[Relevant experience]"));
    assert!(text.contains("## 做法"));
    let empty = RetrievalResult::default();
    assert!(relevant_experiences_attachment(&empty, true).is_none());
    let _ = PreprocessedQuery::default();
    let _ = BTreeMap::<String, String>::new();
}
