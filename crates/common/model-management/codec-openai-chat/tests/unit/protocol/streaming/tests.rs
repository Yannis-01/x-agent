use super::*;
use agent_model_inference_support::sse::{SseTimers, body_frames, check_active};
use bytes::Bytes;
use core_contracts::{CallContext, ModelFailureDetail};
use core_contracts::{ModelAction, ModelContentBlock};
use http_body_util::Full;
use std::time::{Duration, Instant};

fn chunks<'a>(
    body: Full<Bytes>,
    enabled_tools: &'a [TextOperation],
    context: CallContext,
    usage_mode: UsageMode,
) -> ModelChunkStream<'a> {
    let frames = body_frames(body, context.clone(), SseTimers::start(), has_model_content);
    decode_frames(frames, enabled_tools, usage_mode, move || {
        check_active(&context)
    })
}

fn test_context() -> CallContext {
    CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    )
}

#[tokio::test]
async fn recognizes_quota_in_chat_error_frames_and_json_replies() {
    for payload in [
        "event: error\ndata: {\"type\":\"insufficient_quota\",\"code\":128}\n\n",
        "data: {\"error\":{\"message\":\"Account credits exhausted\"}}\n\n",
    ] {
        let body = Full::new(Bytes::from_static(payload.as_bytes()));
        let output: Vec<_> = chunks(body, &[], test_context(), UsageMode::Strict)
            .collect()
            .await;
        assert!(matches!(
            output.as_slice(),
            [ModelChunk::Finish(Err(error))] if error.public_code() == "quota_exhausted"
        ));
    }
    let error =
        super::super::decode(br#"{"error":{"type":"insufficient_quota"}}"#, &[]).unwrap_err();
    assert_eq!(error.public_code(), "quota_exhausted");
}

#[tokio::test]
async fn yields_visible_deltas_then_one_terminal_reply_with_usage() {
    let body = Bytes::from_static(
        concat!(
            "data: {\"id\":\"chat-391\",\"model\":\"upstream-target\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"hidden\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"one\",\"reasoning\":{\"kind\":\"metadata\"},\"reasoning_content\":[]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" two\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\"},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n",
            "data: [DONE]\n\n",
        )
        .as_bytes(),
    );
    let mut output = chunks(Full::new(body), &[], test_context(), UsageMode::Strict);
    let Some(ModelChunk::Start(header)) = output.next().await else {
        panic!("expected one upstream message header");
    };
    assert_eq!(header.message_id.as_deref(), Some("chat-391"));
    assert_eq!(header.model_id.as_deref(), Some("upstream-target"));
    for expected in ["one", " two"] {
        assert!(
            matches!(output.next().await, Some(ModelChunk::TextDelta { block_index: 0, text }) if text == expected)
        );
    }
    assert!(matches!(
        output.next().await,
        Some(ModelChunk::BlockCompleted { block_index: 0, block: ModelContentBlock::Text { text }, .. }) if text == "one two"
    ));
    let Some(ModelChunk::Finish(Ok(reply))) = output.next().await else {
        panic!("expected one successful terminal reply");
    };
    assert!(matches!(reply.action, ModelAction::Final(text) if text == "one two"));
    assert_eq!(reply.usage.input_tokens, 7);
    assert_eq!(reply.usage.output_tokens, 3);
    assert!(output.next().await.is_none());
}

const GATEWAY_REPLY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
    "\"usage\":{\"prompt_tokens\":91,\"completion_tokens\":17,\"total_tokens\":108}}\n\n",
);

const MATCHING_USAGE: &str = r#"{"prompt_tokens":91,"completion_tokens":17,"total_tokens":108}"#;

#[tokio::test]
async fn releases_upstream_frames_before_completed_block_or_failed_finish() {
    for terminated in [true, false] {
        let trailer = if terminated { "data: [DONE]\n\n" } else { "" };
        let body = Full::new(Bytes::from(format!("{GATEWAY_REPLY}{trailer}")));
        let frames = body_frames(body, test_context(), SseTimers::start(), has_model_content);
        let upstream = std::sync::Arc::new(());
        let lifetime = std::sync::Arc::downgrade(&upstream);
        let frames = frames.inspect(move |_| {
            let _ = &upstream;
        });
        let mut output = decode_frames(Box::pin(frames), &[], UsageMode::Strict, || Ok(()));
        assert!(matches!(output.next().await, Some(ModelChunk::Start(_))));
        assert!(matches!(
            output.next().await,
            Some(ModelChunk::TextDelta { .. })
        ));
        assert!(lifetime.upgrade().is_some());

        if terminated {
            assert!(matches!(
                output.next().await,
                Some(ModelChunk::BlockCompleted { .. })
            ));
            assert!(lifetime.upgrade().is_none());
            assert!(matches!(
                output.next().await,
                Some(ModelChunk::Finish(Ok(_)))
            ));
        } else {
            let wire = observation::ObserveWire::default();
            let Some(ModelChunk::Finish(Err(failure))) = wire.scope(output.next()).await else {
                panic!("expected a failed terminal reply");
            };
            assert_eq!(failure.detail(), Some(ModelFailureDetail::Truncated));
            assert_eq!(
                wire.snapshot().diagnostics.failure_stage,
                Some("missing_sse_terminal")
            );
            assert!(lifetime.upgrade().is_none());
        }
    }
}

fn gateway_with_tail(tail: &str, mode: UsageMode) -> ModelChunkStream<'static> {
    let base = GATEWAY_REPLY.replace(&format!(",\"usage\":{MATCHING_USAGE}"), "");
    let body = format!("{base}data: {tail}\n\ndata: [DONE]\n\n");
    chunks(Full::new(Bytes::from(body)), &[], test_context(), mode)
}

#[tokio::test]
async fn gateway_accepts_only_empty_usage_placeholders_after_finish() {
    for choice in [
        r#"{"index":0,"delta":{},"finish_reason":null}"#,
        r#"{"index":0,"delta":{"role":"assistant","content":"","reasoning_content":null,"tool_calls":[]}}"#,
        r#"{"index":0,"delta":null}"#,
        r#"{"index":0}"#,
        r#"{}"#,
        r#"{"index":0,"delta":{},"finish_reason":"stop"}"#,
        r#"{"index":null,"delta":{"content":"","refusal":"","extra":null},"x":1}"#,
        r#"{"delta":{"metadata":{"cached":true}},"finish_reason":"stop"}"#,
    ] {
        let tail = format!(r#"{{"choices":[{choice}],"usage":{MATCHING_USAGE}}}"#);
        let output = gateway_with_tail(&tail, UsageMode::GatewayFinal)
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(output.as_slice(), [
            ModelChunk::Start(_),
            ModelChunk::TextDelta { text, .. },
            ModelChunk::BlockCompleted { .. },
            ModelChunk::Finish(Ok(reply)),
        ] if text == "hello" && reply.usage.input_tokens == 91 && reply.usage.output_tokens == 17));
        let strict = gateway_with_tail(&tail, UsageMode::Strict)
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(strict.last(), Some(ModelChunk::Finish(Err(e))) if e.public_code()=="protocol")
        );
    }
}

#[tokio::test]
async fn gateway_does_not_relax_choice_validation_before_finish() {
    for choice in [r#"{"delta":{}}"#, r#"{"index":0}"#, r#"{"delta":null}"#] {
        let body = format!(
            "data: {{\"choices\":[{choice}],\"usage\":{MATCHING_USAGE}}}\n\n{GATEWAY_REPLY}data: [DONE]\n\n"
        );
        let output = chunks(
            Full::new(Bytes::from(body)),
            &[],
            test_context(),
            UsageMode::GatewayFinal,
        )
        .collect::<Vec<_>>()
        .await;
        assert!(
            matches!(output.last(), Some(ModelChunk::Finish(Err(e))) if e.public_code()=="protocol")
        );
    }
}

#[tokio::test]
async fn gateway_rejects_unsafe_tail_choices_and_invalid_receipts() {
    for choices in [
        r#"[{"index":0,"delta":{"content":"late","tool_calls":[{}]}}]"#,
        r#"[{"index":0,"delta":{"reasoning":true}}]"#,
        r#"[{"index":0,"delta":{"reasoning_details":[{}]}}]"#,
        r#"[{"index":0,"delta":{"refusal":"late"}}]"#,
        r#"[{"index":0,"delta":{"tool_calls":[{"index":0}]}}]"#,
        r#"[{"index":0,"delta":{"function_call":{}}}]"#,
        r#"[{"index":0,"delta":{"role":"user"}}]"#,
        r#"[{"index":0,"delta":{},"finish_reason":"length"}]"#,
        r#"[{"delta":{"content":"late"},"finish_reason":"tool_calls"}]"#,
        r#"[{"delta":{"thinking":"late"}}]"#,
        r#"[{"delta":{"extra":[{"text":"late"}]}}]"#,
        r#"[{"delta":{"tool_calls":[{}]},"finish_reason":"stop"}]"#,
        r#"[{"index":-1,"delta":{}}]"#,
        r#"[{"index":1,"delta":{}}]"#,
        r#"[{"index":0},{"index":0}]"#,
        r#"[{"index":0,"message":{"content":"late"}}]"#,
    ] {
        let tail = format!(r#"{{"choices":{choices},"usage":{MATCHING_USAGE}}}"#);
        let stream = gateway_with_tail(&tail, UsageMode::GatewayFinal)
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(stream.last(), Some(ModelChunk::Finish(Err(e))) if e.public_code()=="protocol")
        );
    }
    for tail in [
        r#"{"choices":[{"index":0,"delta":{}}]}"#,
        r#"{"choices":[{"index":0}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":4}}"#,
    ] {
        let stream = gateway_with_tail(tail, UsageMode::GatewayFinal)
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(stream.last(), Some(ModelChunk::Finish(Err(e))) if e.public_code()=="protocol")
        );
    }
    for (receipt, expected) in [
        (MATCHING_USAGE, 91),
        (r#"{"prompt_tokens":1,"completion_tokens":2}"#, 1),
    ] {
        let body = format!(
            "{GATEWAY_REPLY}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}}}}],\"usage\":{receipt}}}\n\ndata: [DONE]\n\n"
        );
        let stream = chunks(
            Full::new(Bytes::from(body)),
            &[],
            test_context(),
            UsageMode::GatewayFinal,
        )
        .collect::<Vec<_>>()
        .await;
        assert!(
            matches!(stream.last(), Some(ModelChunk::Finish(Ok(reply))) if reply.usage.input_tokens == expected)
        );
    }
}

fn gateway_output(extra_usage: &str, mode: UsageMode) -> ModelChunkStream<'static> {
    let body = format!(
        "{}data: {{\"choices\":[],\"usage\":{extra_usage}}}\n\ndata: [DONE]\n\n",
        GATEWAY_REPLY
    );
    chunks(Full::new(Bytes::from(body)), &[], test_context(), mode)
}

#[tokio::test]
async fn cancellation_after_header_discards_pending_text() {
    let context = test_context();
    let cancellation = context.cancellation_token.clone();
    let body = Full::new(Bytes::from_static(GATEWAY_REPLY.as_bytes()));
    let mut output = chunks(body, &[], context, UsageMode::Strict);
    assert!(matches!(output.next().await, Some(ModelChunk::Start(_))));
    cancellation.cancel();
    let wire = observation::ObserveWire::default();
    let Some(ModelChunk::Finish(Err(failure))) = wire.scope(output.next()).await else {
        panic!("expected cancellation before the first text delta");
    };
    assert_eq!(failure.category, ErrorCategory::Cancelled);
    assert_eq!(wire.snapshot().diagnostics.failure_stage, None);
    assert!(failure.usage.is_none());
    assert!(output.next().await.is_none());
}

#[tokio::test]
async fn gateway_duplicate_terminal_usage_is_accounted_once() {
    let mut output = gateway_output(MATCHING_USAGE, UsageMode::GatewayFinal);
    assert!(matches!(output.next().await, Some(ModelChunk::Start(_))));
    assert!(
        matches!(output.next().await, Some(ModelChunk::TextDelta { block_index: 0, text }) if text == "hello")
    );
    assert!(matches!(
        output.next().await,
        Some(ModelChunk::BlockCompleted { block_index: 0, block: ModelContentBlock::Text { text }, .. }) if text == "hello"
    ));
    let Some(ModelChunk::Finish(Ok(reply))) = output.next().await else {
        panic!("expected one successful terminal reply");
    };
    assert!(matches!(reply.action, ModelAction::Final(text) if text == "hello"));
    assert_eq!(reply.usage.input_tokens, 91);
    assert_eq!(reply.usage.output_tokens, 17);
    assert!(output.next().await.is_none());
}

#[tokio::test]
async fn duplicate_usage_remains_strict_and_gateway_rejects_invalid_snapshots() {
    for (mode, usage) in [
        (UsageMode::Strict, MATCHING_USAGE),
        (
            UsageMode::Strict,
            r#"{"prompt_tokens":91,"completion_tokens":18,"total_tokens":109}"#,
        ),
        (
            UsageMode::GatewayFinal,
            r#"{"prompt_tokens":91,"completion_tokens":17,"total_tokens":109}"#,
        ),
        (
            UsageMode::GatewayFinal,
            r#"{"prompt_tokens":91,"completion_tokens":17,"total_tokens":108,"prompt_tokens_details":{"cached_tokens":92}}"#,
        ),
    ] {
        let mut output = gateway_output(usage, mode);
        assert!(matches!(output.next().await, Some(ModelChunk::Start(_))));
        assert!(matches!(
            output.next().await,
            Some(ModelChunk::TextDelta { .. })
        ));
        let Some(ModelChunk::Finish(Err(failure))) = output.next().await else {
            panic!("expected one failed terminal reply");
        };
        assert_eq!(failure.category, ErrorCategory::Validation);
        assert!(failure.usage.is_none());
        assert!(output.next().await.is_none());
    }
}

#[tokio::test]
async fn gateway_accepts_only_clean_eof_and_latest_valid_usage() {
    let update = r#"{"choices":[{"delta":{"content":"!"}}],"usage":{"prompt_tokens":91,"completion_tokens":18,"total_tokens":109,"prompt_tokens_details":{"cached_tokens":1}}}"#;
    for end in ["", "data: [DONE]\n\n"] {
        let body = format!("{GATEWAY_REPLY}data: {update}\n\n{end}");
        let result = chunks(
            Full::new(Bytes::from(body)),
            &[],
            test_context(),
            UsageMode::GatewayFinal,
        )
        .collect::<Vec<_>>()
        .await;
        assert!(matches!(result.as_slice(), [
            ModelChunk::Start(_), ModelChunk::TextDelta { .. },
            ModelChunk::TextDelta { text, .. }, ModelChunk::BlockCompleted { .. },
            ModelChunk::Finish(Ok(reply))
        ] if text == "!" && reply.usage.output_tokens == 18 && reply.usage.cached_input_tokens == 1
            && matches!(&reply.action, ModelAction::Final(text) if text == "hello!")));
    }
    for body in [
        GATEWAY_REPLY.replace(&format!(",\"usage\":{MATCHING_USAGE}"), ""),
        GATEWAY_REPLY.replace(",\"finish_reason\":\"stop\"", ""),
        format!("{GATEWAY_REPLY}data: {{"),
        format!("{GATEWAY_REPLY}data: {update}\n"),
        format!("{GATEWAY_REPLY}event: error\n"),
        format!(
            "{GATEWAY_REPLY}data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":1}}}}\n\ndata: {update}\n\ndata: [DONE]\n\n"
        ),
    ] {
        let result = chunks(
            Full::new(Bytes::from(body)),
            &[],
            test_context(),
            UsageMode::GatewayFinal,
        )
        .collect::<Vec<_>>()
        .await;
        assert!(matches!(result.last(), Some(ModelChunk::Finish(Err(_)))));
        assert!(
            !result
                .iter()
                .any(|event| matches!(event, ModelChunk::BlockCompleted { .. }))
        );
    }
}

const TOOL_REPLY: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-","type":"function","function":{"name":"count_","arguments":"{\"text\":\""}}]}}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"42","function":{"name":"characters","arguments":"你好\"}"}}]}}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}"#,
    "\n\n",
);

#[tokio::test]
async fn completed_tool_block_reuses_the_validated_terminal_action() {
    let body = Full::new(Bytes::from(format!("{TOOL_REPLY}data: [DONE]\n\n")));
    let mut output = chunks(
        body,
        &[TextOperation::CountCharacters],
        test_context(),
        UsageMode::Strict,
    );
    assert!(matches!(output.next().await, Some(ModelChunk::Start(_))));
    let Some(ModelChunk::BlockCompleted {
        block_index: 0,
        block,
        validated_usage,
    }) = output.next().await
    else {
        panic!("expected the assembled tool block");
    };
    let Some(ModelChunk::Finish(Ok(reply))) = output.next().await else {
        panic!("expected the tool terminal reply");
    };
    assert_eq!(validated_usage, Some(reply.usage));
    let ModelAction::TextTool(call) = reply.action else {
        panic!("expected the terminal tool action");
    };
    assert_eq!(call.call_id, "call-42");
    assert_eq!(
        block,
        ModelContentBlock::ToolUse {
            id: call.call_id,
            name: "count_characters".into(),
            input: serde_json::json!({ "text": call.text }),
        }
    );
    assert!(output.next().await.is_none());
}

#[tokio::test]
async fn unauthorized_or_interrupted_tool_has_no_completed_block() {
    for (tools, end, expected, code) in [
        (
            &[][..],
            "data: [DONE]\n\n",
            ErrorCategory::Validation,
            "protocol",
        ),
        (
            &[TextOperation::CountCharacters][..],
            "",
            ErrorCategory::Unavailable,
            "missing_sse_terminal",
        ),
    ] {
        let body = Full::new(Bytes::from(format!("{TOOL_REPLY}{end}")));
        let mut output = chunks(body, tools, test_context(), UsageMode::Strict);
        assert!(matches!(output.next().await, Some(ModelChunk::Start(_))));
        let Some(ModelChunk::Finish(Err(failure))) = output.next().await else {
            panic!("expected failure without a complete block");
        };
        assert_eq!(failure.category, expected);
        assert_eq!(failure.public_code(), code);
        assert!(failure.usage.is_none());
        assert!(output.next().await.is_none());
    }
}

#[tokio::test]
async fn gateway_uses_final_usage_or_the_latest_early_snapshot() {
    let snapshots = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"he\"}}],",
        "\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1,\"total_tokens\":8}}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"llo\"}}],",
        "\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":2,\"total_tokens\":10}}\n\n",
    );
    let (_, finish) = GATEWAY_REPLY.split_once("\n\n").unwrap();
    for (reply, expected) in [
        (finish.to_owned(), 91),
        (
            finish.replace(&format!(",\"usage\":{MATCHING_USAGE}"), ""),
            8,
        ),
    ] {
        let body = format!("{snapshots}{reply}data: [DONE]\n\n");
        let output = chunks(
            Full::new(Bytes::from(body)),
            &[],
            test_context(),
            UsageMode::GatewayFinal,
        )
        .collect::<Vec<_>>()
        .await;
        let Some(ModelChunk::Finish(Ok(reply))) = output.last() else {
            panic!("expected a successful terminal reply");
        };
        assert!(matches!(&reply.action, ModelAction::Final(text) if text == "hello"));
        assert_eq!(reply.usage.input_tokens, expected);
    }

    let body = format!("{snapshots}{finish}data: [DONE]\n\n");
    let mut strict = chunks(
        Full::new(Bytes::from(body)),
        &[],
        test_context(),
        UsageMode::Strict,
    );
    assert!(matches!(
        strict.next().await,
        Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::Validation
    ));
}

#[tokio::test]
async fn done_without_finish_reason_is_not_a_transport_error() {
    let wire = observation::ObserveWire::default();
    let body = Full::new(Bytes::from_static(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n",
    ));
    let output: Vec<_> = wire
        .scope(chunks(body, &[], test_context(), UsageMode::Strict).collect())
        .await;
    assert!(
        matches!(output.last(), Some(ModelChunk::Finish(Err(error))) if error.public_code() == "missing_finish_reason")
    );
    let diagnostics = wire.snapshot().diagnostics;
    assert_eq!(diagnostics.terminal_received, Some(true));
    assert_eq!(diagnostics.failure_stage, Some("missing_finish_reason"));
    assert_eq!(diagnostics.io_error_kind, None);
}

#[test]
fn first_content_accepts_reasoning_only_when_it_has_text() {
    use serde_json::json;
    let active = |delta| {
        has_model_content(&model_access_contracts::inference::Frame {
            event: None,
            data: serde_json::to_vec(&json!({"choices":[{"index":0,"delta":delta}]})).unwrap(),
        })
    };
    for key in ["reasoning_content", "reasoning"] {
        assert!(active(json!({(key):"progress"})));
        assert!(!active(json!({(key):""})));
        assert!(!active(json!({(key):{"kind":"metadata"}})));
    }
    assert!(active(
        json!({"reasoning_details":[{"type":"reasoning.text","text":"progress"}]})
    ));
    assert!(!active(
        json!({"reasoning_details":[{"type":"reasoning.encrypted","data":"opaque"}]})
    ));
    assert!(!active(json!({"role":"assistant"})));
}
