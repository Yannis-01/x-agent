use super::*;

#[tokio::test]
async fn length_keeps_final_delta_and_usage_without_completing_truncated_tools() {
    let mut output = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":"plan"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"part","tool_calls":[{"index":0,"id":"first","type":"function","function":{"name":"echo","arguments":"{}"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"second","type":"function","function":{"name":"echo","arguments":"{\"value\":"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"ial"},"finish_reason":"length"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10,"prompt_tokens_details":{"cached_tokens":2}}}"#,
        "[DONE]",
    ]);
    let mut completed = Vec::new();
    let mut text = String::new();
    let mut receipts = Vec::new();
    let reply = loop {
        match output.next().await.unwrap().unwrap() {
            Chunk::TextDelta { text: delta, .. } => text.push_str(&delta),
            Chunk::BlockCompleted { block_index, block } => {
                assert_eq!(block_index as usize, completed.len());
                completed.push(block);
            }
            Chunk::Usage(usage) => receipts.push(usage),
            Chunk::Finish(result) => break result.unwrap(),
            _ => {}
        }
    };
    assert!(output.next().await.is_none());
    assert_eq!(text, "partial");
    assert_eq!(reply.finish, StopReason::MaxTokens);
    assert_eq!(receipts, [reply.usage]);
    assert_eq!(reply.usage.input_tokens, 7);
    assert_eq!(reply.usage.output_tokens, 3);
    assert_eq!(reply.usage.cached_input_tokens, 2);
    assert_eq!(reply.content, completed);
    assert!(matches!(completed.as_slice(), [
        ContentBlock::Thinking { thinking, .. }, ContentBlock::Text { text, .. }
    ] if thinking == "plan" && text == "partial"));
}

#[test]
fn length_in_json_keeps_only_safe_blocks_even_for_tool_only_output() {
    for text in [Some("partial"), None] {
        let response = json!({
            "choices": [{"message": {
                "role":"assistant", "content":text,
                "tool_calls":[{"id":"call_1","type":"function",
                    "function":{"name":"echo","arguments":"{"}}]
            }, "finish_reason":"length"}],
            "usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}
        });
        let (reply, truncated_tool) =
            decode_reply(&serde_json::to_vec(&response).unwrap()).unwrap();
        assert!(truncated_tool);
        assert_eq!(reply.finish, StopReason::MaxTokens);
        assert_eq!(reply.usage.output_tokens, 3);
        match text {
            Some(part) => assert!(matches!(reply.content.as_slice(),
                [ContentBlock::Text { text, .. }] if text == part)),
            None => assert!(reply.content.is_empty()),
        }
    }
}

#[tokio::test]
async fn length_on_first_frame_keeps_reasoning_but_filter_still_fails() {
    let output = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":"plan"},"finish_reason":"length"}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#,
        "[DONE]",
    ]);
    let chunks = output.collect::<Vec<_>>().await;
    assert!(matches!(chunks.as_slice(), [
        Ok(Chunk::Start(_)),
        Ok(Chunk::ReasoningDelta { block_index: 0, .. }),
        Ok(Chunk::BlockCompleted { block: ContentBlock::Thinking { thinking, .. }, .. }),
        Ok(Chunk::Usage(usage)),
        Ok(Chunk::Finish(Ok(reply))),
    ] if thinking == "plan" && reply.finish == StopReason::MaxTokens && *usage == reply.usage));

    let filtered = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"content":"blocked"},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#,
        "[DONE]",
    ]).collect::<Vec<_>>().await;
    assert!(matches!(filtered.as_slice(), [
        Ok(Chunk::Start(_)), Ok(Chunk::Finish(Err(error)))
    ] if error.category == ErrorCategory::PermissionDenied && error.usage.is_some()));
}

#[tokio::test]
async fn length_needs_a_valid_receipt_and_stream_terminator() {
    let end = r#"{"choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":"length"}]}"#;
    let receipt =
        r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}"#;
    let invalid =
        r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":9}}"#;
    for mut output in [
        reply_stream([end, "[DONE]"]),
        reply_stream([end, invalid, "[DONE]"]),
        reply_stream([end, receipt]),
    ] {
        let mut failed = false;
        while let Some(chunk) = output.next().await {
            assert!(!failed);
            match chunk.unwrap() {
                Chunk::Start(_) | Chunk::TextDelta { .. } => {}
                Chunk::Finish(Err(_)) => failed = true,
                _ => panic!("invalid stream published a result"),
            }
        }
        assert!(failed);
    }
}

#[test]
fn decodes_tool_call_with_provider_index() {
    let response = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "echo", "arguments": r#"{"command":"echo hi"}"#}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20}
    });
    let (reply, truncated_tool) = decode_reply(&serde_json::to_vec(&response).unwrap()).unwrap();
    assert!(!truncated_tool);

    assert_eq!(reply.finish, StopReason::ToolUse);
    assert!(reply.content.iter().any(|block| matches!(
        block,
        ContentBlock::ToolUse { id, name, input, .. }
            if id == "call_1" && name == "echo" && *input == json!({"command": "echo hi"})
    )));
}

#[test]
fn encodes_separate_tool_results_with_empty_text_blocks() {
    use model_access_contracts::inference::{AdapterMessage, CallPurpose};

    let text = ContentBlock::Text {
        text: String::new(),
        citations: None,
        cache_control: None,
    };
    let tool_use = |id: &str| ContentBlock::ToolUse {
        id: id.into(),
        name: "echo".into(),
        input: json!({"value": id}),
        caller: None,
        cache_control: None,
    };
    let tool_result = |id: &str| AdapterMessage {
        role: Role::User,
        content: MessageContent::Blocks(vec![
            text.clone(),
            ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: Some(MessageContent::Text(id.into())),
                is_error: Some(false),
                cache_control: None,
            },
        ]),
    };
    let call = AdapterCall {
        messages: vec![
            AdapterMessage {
                role: Role::Assistant,
                content: MessageContent::Blocks(vec![tool_use("first"), tool_use("second")]),
            },
            AdapterMessage {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::Extension {
                    block_type: "context.attachment".into(),
                    payload: json!({"type": "internal-metadata"}),
                }]),
            },
            tool_result("first"),
            tool_result("second"),
            AdapterMessage {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::Extension {
                    block_type: "context.attachment".into(),
                    payload: json!({"type": "internal-metadata", "content": "attachment text"}),
                }]),
            },
        ],
        system: Vec::new(),
        tools: Vec::new(),
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: core_contracts::CancellationToken::new(),
    };
    let context = EncodeContext {
        model: "fixture".into(),
        capabilities: Default::default(),
        controls: Default::default(),
        max_output_tokens: None,
    };
    let encoded = encode(&call, &context, ChatThinking::Unspecified).unwrap();
    let request: Value = serde_json::from_slice(&encoded.body).unwrap();
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["tool_call_id"], "first");
    assert_eq!(messages[2]["tool_call_id"], "second");
    assert_eq!(messages[3]["content"], "attachment text");
    assert!(!request.to_string().contains("internal-metadata"));
}

#[tokio::test]
async fn preserves_first_seen_block_order_in_deltas_and_reply() {
    let mut output = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"content":""}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":"think"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"answer"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":" more"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}"#,
        "[DONE]",
    ]);
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::Start(_)
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::ReasoningDelta { block_index: 0, .. }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::TextDelta { block_index: 1, .. }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::ReasoningDelta { block_index: 0, .. }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::BlockCompleted {
            block_index: 0,
            block: ContentBlock::Thinking { .. }
        }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::BlockCompleted {
            block_index: 1,
            block: ContentBlock::Text { .. }
        }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::Usage(_)
    ));
    let Chunk::Finish(Ok(reply)) = output.next().await.unwrap().unwrap() else {
        panic!("expected successful final reply");
    };
    assert!(matches!(
        reply.content.as_slice(),
        [ContentBlock::Thinking { thinking, .. }, ContentBlock::Text { text, .. }]
            if thinking == "think more" && text == "answer"
    ));
}

fn reply_stream<const N: usize>(data: [&str; N]) -> AdapterChunkStream {
    use model_access_contracts::inference::Frame;

    let frames = FrameStream {
        status_code: Some(200),
        frames: Box::pin(futures_util::stream::iter(data.map(|data| {
            Ok(Frame {
                event: None,
                data: data.as_bytes().to_vec(),
            })
        }))),
    };
    let header = BlockHeader {
        attempt_id: 0,
        message_id: None,
        model_request_id: None,
        generation: None,
        resolved_model_id: "fixture".into(),
        resolved_model_name: None,
        logical_model_id: None,
        logical_model_name: None,
    };

    decode_stream(
        wire_frames(frames),
        header,
        CancellationToken::new(),
        UsageMode::Strict,
    )
}

#[tokio::test]
async fn keeps_provider_tool_order_when_fragments_arrive_out_of_order() {
    let data = [
        r#"{"choices":[{"index":0,"delta":{"content":"answer"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"second","type":"function","function":{"name":"echo","arguments":"{\"value\":"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":"think"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"first","type":"function","function":{"name":"echo","arguments":"{}"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"2}"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}"#,
        "[DONE]",
    ];
    let mut output = reply_stream(data);
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::Start(_)
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::TextDelta { block_index: 0, .. }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::ToolCallDelta { block_index: 3, .. }
    ));
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::ReasoningDelta { block_index: 1, .. }
    ));
    for expected in [2, 3] {
        assert!(matches!(
            output.next().await.unwrap().unwrap(),
            Chunk::ToolCallDelta { block_index, .. } if block_index == expected
        ));
    }

    let mut completed = Vec::new();
    for expected in 0..4 {
        let Chunk::BlockCompleted { block_index, block } = output.next().await.unwrap().unwrap()
        else {
            panic!("expected completed block {expected}");
        };
        assert_eq!(block_index, expected);
        completed.push(block);
    }
    assert!(matches!(
        output.next().await.unwrap().unwrap(),
        Chunk::Usage(_)
    ));
    let Chunk::Finish(Ok(reply)) = output.next().await.unwrap().unwrap() else {
        panic!("expected successful final reply");
    };
    assert_eq!(reply.content, completed);
    assert!(matches!(
        reply.content.as_slice(),
        [
            ContentBlock::Text { text, .. },
            ContentBlock::Thinking { thinking, .. },
            ContentBlock::ToolUse { id: first, .. },
            ContentBlock::ToolUse { id: second, input, .. },
        ] if text == "answer" && thinking == "think" && first == "first"
            && second == "second" && *input == json!({"value": 2})
    ));
    assert!(output.next().await.is_none());
}

/// 缓存命中数：OpenAI 标准字段优先，缺省或为 0 时回落到 DeepSeek 系的顶层
/// `prompt_cache_hit_tokens`（否则这类网关的命中会被静默丢成 0）。
#[test]
fn decodes_deepseek_style_cache_hit_tokens() {
    let usage: Usage = serde_json::from_value(json!({
        "prompt_tokens": 91,
        "completion_tokens": 17,
        "total_tokens": 108,
        "prompt_cache_hit_tokens": 64,
        "prompt_cache_miss_tokens": 27
    }))
    .expect("usage");
    assert_eq!(usage.receipt().expect("receipt").cached_input_tokens, 64);

    let usage: Usage = serde_json::from_value(json!({
        "prompt_tokens": 91,
        "completion_tokens": 17,
        "total_tokens": 108,
        "prompt_tokens_details": {"cached_tokens": 1},
        "prompt_cache_hit_tokens": 64
    }))
    .expect("usage");
    assert_eq!(
        usage.receipt().expect("receipt").cached_input_tokens,
        1,
        "标准字段非 0 时优先"
    );

    let usage: Usage = serde_json::from_value(json!({
        "prompt_tokens": 91,
        "completion_tokens": 17,
        "total_tokens": 108,
        "prompt_tokens_details": {"cached_tokens": 0},
        "prompt_cache_hit_tokens": 64
    }))
    .expect("usage");
    assert_eq!(
        usage.receipt().expect("receipt").cached_input_tokens,
        64,
        "网关把 details 填 0 时仍用顶层命中字段"
    );
}
