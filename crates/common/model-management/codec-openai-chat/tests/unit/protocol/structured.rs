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
            decode_reply(&serde_json::to_vec(&response).unwrap(), false).unwrap();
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
    let (reply, truncated_tool) =
        decode_reply(&serde_json::to_vec(&response).unwrap(), false).unwrap();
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
    stream_with_tags(data, false)
}

fn stream_with_tags<const N: usize>(data: [&str; N], tags: bool) -> AdapterChunkStream {
    stream_with_mode(data, tags, UsageMode::Strict)
}

fn stream_with_mode<const N: usize>(
    data: [&str; N],
    tags: bool,
    mode: UsageMode,
) -> AdapterChunkStream {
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
        mode,
        tags,
    )
}

#[tokio::test]
async fn gateway_tail_preserves_tool_action_on_done_or_clean_eof() {
    let tool = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call","type":"function","function":{"name":"echo","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
    let tail =
        r#"{"choices":[{"index":0,"delta":{}}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#;
    let repeated = r#"{"choices":[{"finish_reason":"tool_calls","delta":null}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#;
    let events = stream_with_mode(
        [tool, tail, repeated, "[DONE]"],
        false,
        UsageMode::GatewayFinal,
    )
    .collect::<Vec<_>>()
    .await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Ok(Chunk::Usage(_))))
            .count(),
        1
    );
    assert!(matches!(events.last(), Some(Ok(Chunk::Finish(Ok(reply))))
        if reply.finish == StopReason::ToolUse && reply.content.len() == 1
        && reply.usage.input_tokens == 7 && reply.usage.output_tokens == 3));

    let conflict = repeated.replace("tool_calls", "stop");
    let mismatched = stream_with_mode([tool, &conflict, "[DONE]"], false, UsageMode::GatewayFinal)
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(mismatched.last(), Some(Ok(Chunk::Finish(Err(_))))));

    let eof = stream_with_mode([tool, repeated], false, UsageMode::GatewayFinal)
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(eof.last(), Some(Ok(Chunk::Finish(Ok(reply))))
        if reply.finish == StopReason::ToolUse && reply.content.len() == 1));
    let broken = tool.replace("\"arguments\":\"{}\"", "\"arguments\":\"{\"");
    let late =
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}}]}"#;
    for frames in [[broken.as_str(), tail, repeated], [tool, tail, late]] {
        let rejected = stream_with_mode(frames, false, UsageMode::GatewayFinal)
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(rejected.last(), Some(Ok(Chunk::Finish(Err(_))))));
        assert!(
            !rejected
                .iter()
                .any(|e| matches!(e, Ok(Chunk::BlockCompleted { .. })))
        );
    }
}

#[tokio::test]
async fn gateway_late_deltas_and_snapshots_emit_only_new_text_and_reasoning() {
    let start = r#"{"choices":[{"index":0,"delta":{"content":"hello","reasoning_content":"plan"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#;
    let late = r#"{"choices":[{"delta":{"content":"!","reasoning":" more"}}]}"#;
    let snapshot = r#"{"choices":[{"index":0,"delta":{"content":"hello!","reasoning_details":[{"type":"reasoning.text","text":"plan more"}]},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":4}}"#;
    let output = stream_with_mode([start, late, snapshot], false, UsageMode::GatewayFinal)
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(output.as_slice(), [
        Ok(Chunk::Start(_)),
        Ok(Chunk::ReasoningDelta { block_index: 0,.. }),
        Ok(Chunk::TextDelta { block_index: 1,.. }),
        Ok(Chunk::ReasoningDelta { block_index: 0,.. }),
        Ok(Chunk::TextDelta { block_index: 1, text }),
        Ok(Chunk::BlockCompleted { block_index: 0, .. }),
        Ok(Chunk::BlockCompleted { block_index: 1, .. }),
        Ok(Chunk::Usage(usage)),
        Ok(Chunk::Finish(Ok(reply)))
    ] if text == "!" && usage.output_tokens == 4 && reply.usage == *usage
        && matches!(reply.content.as_slice(), [ContentBlock::Thinking {thinking,..}, ContentBlock::Text {text,..}]
            if thinking == "plan more" && text == "hello!")));

    let strict = stream_with_mode([start, late, "[DONE]"], false, UsageMode::Strict)
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(strict.last(), Some(Ok(Chunk::Finish(Err(_))))));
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

#[tokio::test]
async fn stop_preserves_parallel_calls_and_deduplicates_snapshot_fields() {
    let mut stream = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"b","type":"function","function":{"name":"Read","arguments":"{\"x\":"}},{"index":0,"id":"call-","type":"function","function":{"name":"Re","arguments":"{"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"42","function":{"name":"ad","arguments":"}"}},{"index":1,"id":"b","type":"function","function":{"name":"Read","arguments":"1"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"","function":{"name":"","arguments":"}"}}]},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        "[DONE]",
    ]);
    let mut deltas = Vec::new();
    let mut completed = Vec::new();
    while let Some(chunk) = stream.next().await {
        match chunk.unwrap() {
            Chunk::ToolCallDelta { block_index, delta } => deltas.push((block_index, delta)),
            Chunk::BlockCompleted {
                block:
                    ContentBlock::ToolUse {
                        id, name, input, ..
                    },
                ..
            } => completed.push((id, name, input)),
            Chunk::Finish(result) => assert_eq!(result.ok().unwrap().finish, StopReason::ToolUse),
            _ => {}
        }
    }
    assert_eq!(
        completed,
        [
            ("call-42".into(), "Read".into(), json!({})),
            ("b".into(), "Read".into(), json!({"x":1}))
        ]
    );
    for (index, (id, name, input)) in completed.iter().enumerate() {
        let parts = deltas
            .iter()
            .filter(|(i, _)| *i == index as u32 + 2)
            .map(|(_, d)| d);
        assert_eq!(
            &parts
                .clone()
                .filter_map(|d| d.id.as_deref())
                .collect::<String>(),
            id
        );
        assert_eq!(
            &parts
                .clone()
                .filter_map(|d| d.name.as_deref())
                .collect::<String>(),
            name
        );
        assert_eq!(
            parts.map(|d| d.partial_json.as_str()).collect::<String>(),
            input.to_string()
        );
    }
}

#[test]
fn stop_validates_tool_arguments_and_respects_filtered_terminals() {
    let mut reply = json!({
        "choices":[{"message":{"role":"assistant","content":"checking","tool_calls":[
            {"id":"call_1","type":"function","function":{"name":"Read","arguments":"{}"}}
        ]},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":3,"completion_tokens":2}
    });
    let decode = |reply: &Value| decode_reply(&serde_json::to_vec(reply).unwrap(), false);
    assert_eq!(decode(&reply).unwrap().0.finish, StopReason::ToolUse);
    reply["choices"][0]["finish_reason"] = json!("length");
    let (limited, truncated) = decode(&reply).unwrap();
    assert!(truncated);
    assert_eq!(limited.finish, StopReason::MaxTokens);
    assert_eq!(limited.content.len(), 1);
    reply["choices"][0]["finish_reason"] = json!("content_filter");
    assert!(decode(&reply).is_err());
    reply["choices"][0]["finish_reason"] = json!("stop");
    for arguments in ["{", "[]", "null"] {
        reply["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] = json!(arguments);
        assert!(decode(&reply).is_err());
    }
}

#[tokio::test]
async fn structured_reasoning_ignores_opaque_details_and_prefers_native_text() {
    let mut stream = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"reasoning_details":[{"type":"reasoning.text","text":"one"},{"type":"reasoning.encrypted","data":"opaque"},{"type":"reasoning.text","text":" two"}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"reasoning":" three","reasoning_details":[{"type":"reasoning.text","text":" three"}],"content":"answer"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        "[DONE]",
    ]);
    let mut thinking = String::new();
    while let Some(chunk) = stream.next().await {
        match chunk.unwrap() {
            Chunk::ReasoningDelta {
                delta:
                    model_access_contracts::inference::ReasoningDelta::Thinking { text: part, .. },
                ..
            } => thinking.push_str(&part),
            Chunk::Finish(result) => assert!(
                matches!(result.ok().unwrap().content.as_slice(),[ContentBlock::Thinking{thinking,..},ContentBlock::Text{text,..}] if thinking=="one two three" && text=="answer")
            ),
            _ => {}
        }
    }
    assert_eq!(thinking, "one two three");
}

#[tokio::test]
async fn length_inside_reasoning_tags_keeps_thinking_without_exposing_text() {
    let check = |reply: ModelReply| {
        assert_eq!(reply.finish, StopReason::MaxTokens);
        assert!(matches!(reply.content.as_slice(),
            [ContentBlock::Thinking { thinking, .. }] if thinking == "plan"));
    };
    let body = br#"{"choices":[{"message":{"role":"assistant","content":"<think>plan"},"finish_reason":"length"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#;
    check(decode_reply(body, true).unwrap().0);
    let mut stream = stream_with_tags(
        [
            r#"{"choices":[{"index":0,"delta":{"content":"<think>pl"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"an"},"finish_reason":"length"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
            "[DONE]",
        ],
        true,
    );
    let mut finishes = 0;
    while let Some(chunk) = stream.next().await {
        match chunk.unwrap() {
            Chunk::TextDelta { .. } => panic!("reasoning leaked into text"),
            Chunk::Finish(result) => {
                check(result.unwrap());
                finishes += 1;
            }
            _ => {}
        }
    }
    assert_eq!(finishes, 1);
}

#[tokio::test]
async fn tagged_reasoning_is_opt_in_and_handles_partial_delimiters() {
    const DATA: [&str; 5] = [
        r#"{"choices":[{"index":0,"delta":{"content":"<thi"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"nking>plan</th"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"inking>show <think>code</think>"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        "[DONE]",
    ];
    for enabled in [true, false] {
        let mut stream = stream_with_tags(DATA, enabled);
        let mut visible = String::new();
        let mut reasoning = String::new();
        while let Some(chunk) = stream.next().await {
            match chunk.unwrap() {
                Chunk::TextDelta { text, .. } => visible.push_str(&text),
                Chunk::ReasoningDelta {
                    delta: model_access_contracts::inference::ReasoningDelta::Thinking { text, .. },
                    ..
                } => reasoning.push_str(&text),
                Chunk::Finish(result) => {
                    assert_eq!(result.ok().unwrap().finish, StopReason::EndTurn)
                }
                _ => {}
            }
        }
        assert_eq!(reasoning, if enabled { "plan" } else { "" });
        assert_eq!(
            visible,
            if enabled {
                "show <think>code</think>"
            } else {
                "<thinking>plan</thinking>show <think>code</think>"
            }
        );
    }
    let json = br#"{"choices":[{"message":{"role":"assistant","reasoning":"plan","content":"<think>plan</think>answer"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
    let (reply, _) = decode_reply(json, true).unwrap();
    assert!(
        matches!(reply.content.as_slice(),[ContentBlock::Text{text,..},ContentBlock::Thinking{thinking,..}] if text=="answer" && thinking=="plan")
    );
}

#[tokio::test]
async fn repeated_arguments_survive_cumulative_or_initially_empty_identifiers() {
    let mut stream = reply_stream([
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"","type":"function","function":{"name":"","arguments":"{\"v\":\""}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_","function":{"name":"Re","arguments":"x"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"Read","arguments":"x"}}]}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"Read","arguments":"\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
        "[DONE]",
    ]);
    let mut count = 0;
    while let Some(chunk) = stream.next().await {
        if let Chunk::BlockCompleted {
            block: ContentBlock::ToolUse {
                id, name, input, ..
            },
            ..
        } = chunk.unwrap()
        {
            assert_eq!(
                (id.as_str(), name.as_str(), input),
                ("call_1", "Read", json!({"v":"xx"}))
            );
            count += 1;
        }
    }
    assert_eq!(count, 1);
}

#[tokio::test]
async fn broken_tool_streams_never_complete_an_action() {
    let start = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"Read","arguments":"{}"}}]}}]}"#;
    let stop = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
    for (frame, end) in [
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_b","type":"function","function":{"name":"Read"}}]}}]}"#,
            "[DONE]",
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"Write"}}]}}]}"#,
            "[DONE]",
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_a","type":"function","function":{"name":"Read","arguments":"{}"}}]}}]}"#,
            "[DONE]",
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"content":"<think>unclosed"}}]}"#,
            "[DONE]",
        ),
        (r#"{"choices":[{"index":0,"delta":{}}]}"#, ""),
    ] {
        let mut stream = stream_with_tags([start, frame, stop, end], true);
        let mut failed = false;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(Chunk::BlockCompleted { .. } | Chunk::Finish(Ok(_))) => {
                    panic!("invalid tool completed")
                }
                Ok(Chunk::Finish(Err(_))) | Err(_) => failed = true,
                _ => {}
            }
        }
        assert!(failed);
    }
}

#[tokio::test]
async fn five_interleaved_calls_keep_their_original_indices() {
    let frame = |order: [u32; 5], first: bool| {
        let calls = order.map(|i| json!({
            "index": i, "type":"function", "id":format!("call_{i}"),
            "function":{"name":"Read","arguments":if first {r#"{"n":"#.to_string()} else {format!("{i}}}")}}
        }));
        json!({"choices":[{"index":0,"delta":{"tool_calls":calls}}]}).to_string()
    };
    let start = frame([2, 4, 0, 3, 1], true);
    let end = frame([3, 0, 1, 4, 2], false);
    let mut stream = reply_stream([
        &start,
        &end,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
        "[DONE]",
    ]);
    let mut indices = Vec::new();
    while let Some(chunk) = stream.next().await {
        if let Chunk::BlockCompleted {
            block_index,
            block: ContentBlock::ToolUse {
                id, name, input, ..
            },
        } = chunk.unwrap()
        {
            let i = block_index - 2;
            assert_eq!(id, format!("call_{i}"));
            assert_eq!(name, "Read");
            assert_eq!(input, json!({"n":i}));
            indices.push(i);
        }
    }
    assert_eq!(indices, [0, 1, 2, 3, 4]);
}

#[test]
fn chat_history_requires_tools_and_verified_unsigned_assistant_text() {
    use model_access_contracts::inference::{AdapterMessage, CallPurpose, ToolSchema};
    let mut call = AdapterCall {
        messages: vec![
            AdapterMessage {
                role: Role::User,
                content: MessageContent::Text("task".into()),
            },
            AdapterMessage {
                role: Role::Assistant,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Thinking {
                        thinking: "plan\n".into(),
                        signature: None,
                    },
                    ContentBlock::Thinking {
                        thinking: "another adapter".into(),
                        signature: None,
                    },
                    ContentBlock::Thinking {
                        thinking: "signed".into(),
                        signature: Some("opaque".into()),
                    },
                    ContentBlock::RedactedThinking {
                        data: "hidden".into(),
                    },
                    ContentBlock::Text {
                        text: "answer".into(),
                        citations: None,
                        cache_control: None,
                    },
                ]),
            },
        ],
        system: vec![],
        tools: vec![],
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    };
    let context = EncodeContext {
        model: "fixture".into(),
        capabilities: Default::default(),
        controls: Default::default(),
        max_output_tokens: None,
    };
    let encode_history = |call: &AdapterCall| {
        let request = encode_with_history(call, &context, ChatThinking::Unspecified, |s| {
            s != "another adapter"
        })
        .unwrap();
        serde_json::from_slice::<Value>(&request.body).unwrap()["messages"][1].clone()
    };
    let plain = json!({"role":"assistant","content":"answer"});
    assert_eq!(encode_history(&call), plain);
    call.tools.push(ToolSchema {
        name: "Read".into(),
        description: None,
        input_schema: json!({"type":"object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    });
    let default = encode(&call, &context, ChatThinking::Unspecified).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&default.body).unwrap()["messages"][1],
        plain
    );
    assert_eq!(
        encode_history(&call),
        json!({"role":"assistant","content":"answer","reasoning_content":"plan\n"})
    );

    // 与现场相同的两轮 Read。当前轮的思考开关与历史回传互不影响。
    call.tools[0].name = "Read".into();
    call.messages.truncate(1);
    for n in 1..=2 {
        let id = format!("test_read_{n}");
        call.messages.push(AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                ContentBlock::Text {
                    text: format!("<think>plan{n}</think>visible{n}"),
                    citations: None,
                    cache_control: None,
                },
                ContentBlock::ToolUse {
                    id: id.clone(),
                    name: "Read".into(),
                    caller: None,
                    input: json!({"file_path":"input.txt"}),
                    cache_control: None,
                },
            ]),
        });
        call.messages.push(AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: Some(MessageContent::Text("21".into())),
                is_error: Some(false),
                cache_control: None,
            }]),
        });
    }
    for thinking in [true, false] {
        for replay in [true, false] {
            let req =
                encode_with_history(&call, &context, ChatThinking::Qwen(thinking), |_| replay)
                    .unwrap();
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(body["enable_thinking"], thinking);
            for n in 1..=2usize {
                let assistant = &body["messages"][2 * n - 1];
                assert_eq!(assistant["content"], format!("visible{n}"));
                assert_eq!(
                    assistant.get("reasoning_content"),
                    replay.then(|| json!(format!("plan{n}"))).as_ref()
                );
                assert_eq!(
                    assistant["tool_calls"][0]["id"],
                    body["messages"][2 * n]["tool_call_id"]
                );
            }
        }
    }
}
