use super::*;
use agent_model_inference_support::sse::{SseTimers, body_frames};
use core_contracts::CallContext;
use model_access_contracts::inference::CallFailure;
fn header_for_test() -> BlockHeader {
    BlockHeader {
        attempt_id: 0,
        message_id: None,
        model_request_id: None,
        generation: None,
        resolved_model_id: "fixture".into(),
        resolved_model_name: None,
        logical_model_id: None,
        logical_model_name: None,
    }
}
fn text_of(reply: &ModelReply) -> String {
    reply
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn chunks<'a>(
    body: Full<Bytes>,
    tools: &'a [TextOperation],
    context: CallContext,
) -> std::pin::Pin<Box<dyn Stream<Item = Chunk> + Send + 'a>> {
    Box::pin(
        decode_frames(
            body_frames(body, context, SseTimers::start(), has_model_content),
            ToolSet::Fixed(tools.to_vec()),
            header_for_test(),
        )
        .filter(|chunk| {
            futures_util::future::ready(!matches!(
                chunk,
                Chunk::BlockStart { .. } | Chunk::Usage(_)
            ))
        }),
    )
}
use core_contracts::TextToolCall;
use http_body_util::Full;
use std::time::{Duration, Instant};

const USAGE: &str = r#"{"input_tokens":11,"output_tokens":4,"total_tokens":15,"input_tokens_details":{"cached_tokens":3}}"#;

fn context() -> CallContext {
    CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    )
}

fn body(events: &[Value]) -> Full<Bytes> {
    let frames = events
        .iter()
        .map(|event| format!("data: {event}\r\n\r\n"))
        .collect::<String>();
    Full::new(frames.into())
}

fn reply(text: &str) -> Value {
    json!({
        "id": "resp_1", "model": "model-a", "status": "completed",
        "output": [{"type": "message", "id": "msg_1", "role": "assistant",
            "content": [{"type": "output_text", "text": text}]}],
        "usage": serde_json::from_str::<Value>(USAGE).unwrap()
    })
}

fn request(messages: &[KernelMessage]) -> KernelModelRequest<'_> {
    KernelModelRequest {
        messages,
        remaining_tokens: 32,
        remaining_cost_micros: 0,
    }
}

#[test]
fn encodes_instructions_and_fixed_tools_with_call_id_continuation() {
    let messages = [
        KernelMessage::System("system-one".into()),
        KernelMessage::System("system-two".into()),
        KernelMessage::User("hello".into()),
        KernelMessage::ToolCall(TextToolCall {
            call_id: "call_1".into(),
            operation: TextOperation::Uppercase,
            text: "hello".into(),
        }),
        KernelMessage::ToolResult {
            call_id: "call_1".into(),
            feedback: TextToolFeedback::Completed("HELLO".into()),
        },
    ];
    let encoded = encode(
        &request(&messages),
        "model-a",
        &[TextOperation::Uppercase],
        &TextToolCatalog::default(),
        true,
        Default::default(),
        None,
    )
    .unwrap();
    let payload: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(payload["instructions"], "system-one\n\nsystem-two");
    assert_eq!(payload["model"], "model-a");
    assert_eq!(payload["max_output_tokens"], 32);
    assert_eq!(payload["stream"], true);
    assert_eq!(payload["store"], false);
    assert_eq!(payload["parallel_tool_calls"], false);
    assert_eq!(
        payload["input"][0],
        json!({"role":"user","content":"hello"})
    );
    assert_eq!(payload["input"][1]["type"], "function_call");
    assert_eq!(payload["input"][1]["call_id"], "call_1");
    assert_eq!(
        payload["input"][2],
        json!({"type":"function_call_output","call_id":"call_1","output":"HELLO"})
    );
    assert_eq!(
        payload["tools"][0]["name"],
        text_tool_name(TextOperation::Uppercase)
    );
    assert!(payload["tools"][0].get("function").is_none());
    assert!(
        encode(
            &request(&messages[..4]),
            "model-a",
            &[TextOperation::Uppercase],
            &TextToolCatalog::default(),
            true,
            Default::default(),
            None,
        )
        .is_err()
    );
    assert!(
        encode(
            &request(&messages),
            "model-a",
            &[],
            &TextToolCatalog::default(),
            true,
            Default::default(),
            None,
        )
        .is_err()
    );
}

#[tokio::test]
async fn shares_terminal_validation_for_json_and_sse_and_deduplicates_text_snapshot() {
    let response = reply("Hello world");
    let mut output = chunks(
        body(&[
            json!({"type":"response.created","response":{"id":"resp_1","model":"model-a"}}),
            json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg_1","delta":"Hello"}),
            json!({"type":"response.output_text.done","output_index":0,"content_index":0,"item_id":"msg_1","text":"Hello world"}),
            json!({"type":"response.completed","response":response}),
        ]),
        &[],
        context(),
    );
    let Some(Chunk::Start(header)) = output.next().await else {
        panic!("missing header");
    };
    assert_eq!(header.model_request_id.as_deref(), Some("resp_1"));
    assert!(
        matches!(output.next().await, Some(Chunk::TextDelta { block_index: 0, text }) if text == "Hello")
    );
    assert!(
        matches!(output.next().await, Some(Chunk::TextDelta { block_index: 0, text }) if text == " world")
    );
    assert!(
        matches!(output.next().await, Some(Chunk::BlockCompleted { block_index: 0, block: ContentBlock::Text { text,.. }, .. }) if text == "Hello world")
    );
    let Some(Chunk::Finish(Ok(streamed))) = output.next().await else {
        panic!("missing final reply");
    };
    assert!(output.next().await.is_none());
    let (_, json) = decode(
        response.to_string().as_bytes(),
        &ToolSet::Fixed(vec![]),
        header_for_test(),
    )
    .unwrap();
    assert_eq!(text_of(&streamed), "Hello world");
    assert_eq!(text_of(&json), "Hello world");
    assert_eq!(streamed.usage, json.usage);
    assert_eq!(streamed.usage.cached_input_tokens, 3);
}

#[tokio::test]
async fn multiple_blocks_keep_indexes_and_final_snapshot_order() {
    let mut response = reply("first");
    response["output"][0]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"output_text","text":" second"}));
    let mut model = chunks(
        body(&[
            json!({"type":"response.output_text.delta","output_index":0,"content_index":1,"item_id":"msg_1","delta":" second"}),
            json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg_1","delta":"first"}),
            json!({"type":"response.completed","response":response}),
        ]),
        &[],
        context(),
    );
    assert!(matches!(model.next().await, Some(Chunk::Start(_))));
    assert!(
        matches!(model.next().await, Some(Chunk::TextDelta { block_index:0, text }) if text == " second")
    );
    assert!(
        matches!(model.next().await, Some(Chunk::TextDelta { block_index:1, text }) if text == "first")
    );
    assert!(matches!(
        model.next().await,
        Some(Chunk::BlockCompleted { block_index: 1, .. })
    ));
    assert!(matches!(
        model.next().await,
        Some(Chunk::BlockCompleted { block_index: 0, .. })
    ));
    assert!(
        matches!(model.next().await, Some(Chunk::Finish(Ok(reply))) if text_of(&reply) == "first second")
    );
    assert!(model.next().await.is_none());
}

#[tokio::test]
async fn function_fragments_use_call_id_and_never_expose_an_incomplete_tool() {
    let mut response = reply("");
    response["output"] = json!([{
        "type":"function_call", "id":"fc_1", "call_id":"call_1", "status":"completed",
        "name":text_tool_name(TextOperation::Uppercase), "arguments":"{\"text\":\"hello\"}"
    }]);
    let start = json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{\"text\":"});
    let end = json!({"type":"response.function_call_arguments.done","output_index":0,"item_id":"fc_1","arguments":"{\"text\":\"hello\"}"});
    let state = [TextOperation::Uppercase];
    let events = [
        start,
        end,
        json!({"type":"response.completed","response":response}),
    ];
    let output: Vec<_> = chunks(body(&events), &state, context()).collect().await;
    assert!(matches!(output.as_slice(), [Chunk::Start(_),
        Chunk::BlockCompleted { block: ContentBlock::ToolUse { id, .. }, .. },
        Chunk::Finish(Ok(ModelReply { finish:StopReason::ToolUse,content, .. }))
    ] if id == "call_1" && matches!(content.as_slice(),[ContentBlock::ToolUse{id,..}] if id=="call_1")));
    for forbidden in [
        chunks(body(&events[..1]), &state, context()),
        chunks(body(&events), &[], context()),
    ] {
        assert!(matches!(
            forbidden.collect::<Vec<_>>().await.as_slice(),
            [Chunk::Finish(Err(_))]
        ));
    }
}

#[tokio::test]
async fn recognizes_quota_in_responses_error_events_and_failed_responses() {
    for event in [
        json!({"type":"error", "message":"Account credits exhausted"}),
        json!({"type":"error", "error":{"type":"insufficient_quota","code":42}}),
        json!({"type":"response.failed","response":{
            "status":"failed","error":{"code":"quota_exceeded"}
        }}),
    ] {
        let output: Vec<_> = chunks(body(&[event]), &[], context()).collect().await;
        assert!(matches!(
            output.as_slice(),
            [Chunk::Finish(Err(error))] if error.error_code.as_deref() == Some("quota_exhausted")
        ));
    }
    let error = decode(
        br#"{"error":{"message":"Account credits exhausted"}}"#,
        &ToolSet::Fixed(vec![]),
        header_for_test(),
    )
    .err()
    .unwrap();
    assert_eq!(error.public_code(), "quota_exhausted");
}

#[tokio::test]
async fn a_failed_or_truncated_stream_has_one_failed_terminal() {
    let error = json!({"type":"response.failed","response":{"status":"failed","error":{"code":"rate_limit_exceeded"}}});
    let output: Vec<_> = chunks(body(&[error]), &[], context()).collect().await;
    assert!(matches!(
        output.as_slice(),
        [Chunk::Finish(Err(CallFailure {
            category: ErrorCategory::RateLimited,
            ..
        }))]
    ));
    for event in [
        None,
        Some(json!({"type":"response.completed","response":{"status":"completed"}})),
        Some(json!({"type":"response.completed","response":reply("different")})),
    ] {
        let mut events = vec![
            json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg_1","delta":"partial"}),
        ];
        let missing_terminal = event.is_none();
        events.extend(event);
        let wire = agent_model_inference_support::observation::ObserveWire::default();
        let output: Vec<_> = wire
            .scope(chunks(body(&events), &[], context()).collect())
            .await;
        assert_eq!(
            wire.snapshot().diagnostics.failure_stage,
            missing_terminal.then_some("missing_sse_terminal")
        );
        assert!(matches!(
            output.as_slice(),
            [
                Chunk::Start(_),
                Chunk::TextDelta { .. },
                Chunk::Finish(Err(_))
            ]
        ));
    }
}

#[test]
fn successful_http_status_does_not_mask_json_error_envelope() {
    let error = decode(
        br#"{"error":{"code":"rate_limit_exceeded"}}"#,
        &ToolSet::Fixed(vec![]),
        header_for_test(),
    )
    .err()
    .unwrap();
    assert_eq!(error.category, ErrorCategory::RateLimited);
    assert!(error.usage.is_none());
}

#[tokio::test]
async fn cancellation_between_events_never_publishes_a_successful_terminal() {
    let context = context();
    let cancel = context.cancellation_token.clone();
    let mut output = chunks(
        body(&[
            json!({"type":"response.created","response":{"id":"resp_1","model":"model-a"}}),
            json!({"type":"response.completed","response":reply("Hello")}),
        ]),
        &[],
        context,
    );
    assert!(matches!(output.next().await, Some(Chunk::Start(_))));
    cancel.cancel();
    assert!(matches!(
        output.next().await,
        Some(Chunk::Finish(Err(CallFailure {
            category: ErrorCategory::Cancelled,
            usage: None,
            ..
        })))
    ));
    assert!(output.next().await.is_none());
}

#[tokio::test]
async fn output_limit_in_json_and_sse_preserves_usage_even_with_only_pending_tools() {
    let tools = ToolSet::Declared(["echo".to_owned()].into());
    for with_text in [true, false] {
        let mut response = reply("partial");
        response["status"] = "incomplete".into();
        response["incomplete_details"] = json!({"reason":"max_output_tokens"});
        let output = response["output"].as_array_mut().unwrap();
        if !with_text {
            output.clear();
        }
        output.push(json!({
            "type":"function_call", "id":"fc_1", "call_id":"call_1", "status":"in_progress",
            "name":"echo", "arguments":"{"
        }));
        let (events, expected) = decode(
            &serde_json::to_vec(&response).unwrap(),
            &tools,
            header_for_test(),
        )
        .unwrap();
        assert_eq!(expected.finish, StopReason::MaxTokens);
        assert_eq!(expected.usage.input_tokens, 11);
        assert_eq!(expected.usage.output_tokens, 4);
        assert_eq!(expected.usage.cached_input_tokens, 3);
        assert_eq!(expected.content.len(), usize::from(with_text));
        assert_eq!(text_of(&expected), if with_text { "partial" } else { "" });
        let frames = body_frames(
            body(&[json!({"type":"response.incomplete","response":response})]),
            context(),
            SseTimers::start(),
            has_model_content,
        );
        let chunks: Vec<_> = decode_frames(frames, tools.clone(), header_for_test())
            .collect()
            .await;
        assert!(matches!(chunks.last(), Some(Chunk::Finish(Ok(reply))) if reply == &expected));
        assert_eq!(chunks.len(), events.len() + 1);
        for stream in [&chunks, &events] {
            assert!(stream.iter().any(|chunk| matches!(chunk,
                Chunk::Extension {kind, ..} if kind == agent_model_inference_support::tools::TRUNCATED_TOOL_CALL)));
            assert!(!stream.iter().any(|chunk| matches!(
                chunk,
                Chunk::BlockCompleted {
                    block: ContentBlock::ToolUse { .. },
                    ..
                }
            )));
        }
    }
}

#[tokio::test]
async fn validated_output_limit_keeps_text_but_never_runs_a_pending_tool() {
    let mut response = reply("partial");
    response["status"] = "incomplete".into();
    response["incomplete_details"] = json!({"reason":"max_output_tokens"});
    response["output"].as_array_mut().unwrap().push(json!({
        "type":"function_call", "id":"fc_1", "call_id":"call_1", "status":"in_progress",
        "name":text_tool_name(TextOperation::Uppercase), "arguments":"unfinished"
    }));
    let output: Vec<_> = chunks(
        body(&[json!({"type":"response.incomplete","response":response})]),
        &[TextOperation::Uppercase],
        context(),
    )
    .collect()
    .await;
    assert!(matches!(output.as_slice(), [
        Chunk::Start(_), Chunk::TextDelta { .. },
        Chunk::BlockCompleted { block: ContentBlock::Text { .. }, .. },
        Chunk::Finish(Ok(reply))
     ] if text_of(reply)=="partial" && reply.finish==StopReason::MaxTokens && reply.content.len()==1));
}

async fn structured(events: &[Value]) -> Vec<Chunk> {
    decode_frames(
        body_frames(
            body(events),
            context(),
            SseTimers::start(),
            has_model_content,
        ),
        ToolSet::Declared(HashSet::from(["Read".to_string()])),
        header_for_test(),
    )
    .collect()
    .await
}

fn summary_event(kind: &str, index: u32, text: &str) -> Value {
    let mut event = json!({"type":format!("response.reasoning_summary_text.{kind}"),
        "output_index":0,"item_id":"rs_0","summary_index":index});
    event[if kind == "delta" { "delta" } else { "text" }] = json!(text);
    event
}

fn summarized() -> Value {
    let mut result = reply("answer");
    result["output"].as_array_mut().unwrap().insert(
        0,
        json!({
            "type":"reasoning","id":"rs_0","summary":[
                {"type":"summary_text","text":"first"},
                {"type":"summary_text","text":"第二"}
            ],"encrypted_content":"opaque","content":[{"type":"reasoning_text","text":"private"}]
        }),
    );
    result
}

#[tokio::test]
async fn summaries_keep_stream_indices_and_emit_only_missing_suffixes() {
    let response = summarized();
    let events = [
        summary_event("delta", 1, "第"),
        summary_event("delta", 0, "first"),
        summary_event("done", 1, "第二"),
        json!({"type":"response.reasoning_summary_part.done","summary_index":1,"output_index":0,
            "item_id":"rs_0","part":{"type":"summary_text","text":"第二"}}),
        json!({"type":"response.completed","response":response}),
    ];
    let chunks = structured(&events).await;
    let mut parts = BTreeMap::<u32, String>::new();
    let mut starts = Vec::new();
    for chunk in &chunks {
        match chunk {
            Chunk::BlockStart {
                block_index,
                r#type: ContentBlockType::Reasoning,
            } => starts.push(*block_index),
            Chunk::ReasoningDelta {
                block_index,
                delta:
                    model_access_contracts::inference::ReasoningDelta::Thinking {
                        text,
                        signature: None,
                    },
            } => parts.entry(*block_index).or_default().push_str(text),
            Chunk::BlockCompleted {
                block_index,
                block:
                    ContentBlock::Thinking {
                        thinking,
                        signature: None,
                    },
            } => assert_eq!(&parts[block_index], thinking),
            _ => {}
        }
    }
    assert_eq!(starts, [0, 1]);
    assert_eq!(
        parts,
        BTreeMap::from([(0, "第二".into()), (1, "first".into())])
    );
    let Some(Chunk::Finish(Ok(reply))) = chunks.last() else {
        panic!("expected completed response")
    };
    assert_eq!(text_of(reply), "answer");
    assert!(
        matches!(&reply.content[..],[ContentBlock::Thinking{thinking:a,..},ContentBlock::Thinking{thinking:b,..}, ContentBlock::Text{..}] if a=="first" && b=="第二")
    );
    let (_, json_reply) = decode(
        &serde_json::to_vec(&response).unwrap(),
        &ToolSet::Declared(HashSet::new()),
        header_for_test(),
    )
    .unwrap();
    assert_eq!(json_reply.content, reply.content);
    let fixed = chunks_for_fixed(&events).await;
    assert!(
        matches!(fixed.last(),Some(Chunk::Finish(Ok(reply))) if matches!(reply.content.as_slice(),[ContentBlock::Text{..}]))
    );
}

async fn chunks_for_fixed(events: &[Value]) -> Vec<Chunk> {
    chunks(body(events), &[], context()).collect().await
}

#[tokio::test]
async fn summary_activity_and_conflicts_never_promote_private_data_or_incomplete_tools() {
    let active = |v: Value| {
        has_model_content(&model_access_contracts::inference::Frame {
            event: None,
            data: v.to_string().into_bytes(),
        })
    };
    assert!(active(summary_event("delta", 0, "x")));
    assert!(active(summary_event("done", 0, "ok")));
    assert!(!active(summary_event("delta", 0, "")));
    assert!(!active(
        json!({"type":"response.reasoning_text.delta","delta":"opaque"})
    ));
    let mut response = summarized();
    response["output"][1] =
        json!({"type":"function_call","id":"fc","name":"Read","arguments":"{}","call_id":"call"});
    let mut wrong_id = summary_event("delta", 0, "first");
    wrong_id["item_id"] = json!("different");
    for invalid in [
        summary_event("delta", 0, "bad"),
        summary_event("done", 0, "fir"),
        wrong_id,
        summary_event("delta", 3, "missing"),
    ] {
        let chunks = structured(&[
            invalid,
            json!({"type":"response.completed","response":response}),
        ])
        .await;
        assert!(matches!(chunks.last(), Some(Chunk::Finish(Err(_)))));
        assert!(!chunks.iter().any(|c| matches!(
            c,
            Chunk::BlockCompleted {
                block: ContentBlock::ToolUse { .. },
                ..
            }
        )));
    }
    response["output"].as_array_mut().unwrap().truncate(1);
    let chunks = structured(&[json!({"type":"response.completed","response":response})]).await;
    assert!(matches!(chunks.last(), Some(Chunk::Finish(Err(_)))));
}
