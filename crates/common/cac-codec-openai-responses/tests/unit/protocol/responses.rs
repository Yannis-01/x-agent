use super::*;
use core_contracts::CallContext;
use model_inference_support::sse::{SseTimers, body_frames};

fn chunks<'a>(
    body: Full<Bytes>,
    tools: &'a [TextOperation],
    context: CallContext,
) -> ModelChunkStream<'a> {
    decode_frames(
        body_frames(body, context, SseTimers::start(), has_model_content),
        tools,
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
    let Some(ModelChunk::BlockStart(header)) = output.next().await else {
        panic!("missing header");
    };
    assert_eq!(header.message_id.as_deref(), Some("resp_1"));
    assert!(
        matches!(output.next().await, Some(ModelChunk::TextDelta { block_index: 0, text }) if text == "Hello")
    );
    assert!(
        matches!(output.next().await, Some(ModelChunk::TextDelta { block_index: 0, text }) if text == " world")
    );
    assert!(
        matches!(output.next().await, Some(ModelChunk::BlockCompleted { block_index: 0, block: ModelContentBlock::Text { text }, .. }) if text == "Hello world")
    );
    let Some(ModelChunk::Finish(Ok(streamed))) = output.next().await else {
        panic!("missing final reply");
    };
    assert!(output.next().await.is_none());
    let json = decode(response.to_string().as_bytes(), &[]).unwrap();
    assert!(matches!(streamed.action, ModelAction::Final(text) if text == "Hello world"));
    assert!(matches!(json.action, ModelAction::Final(text) if text == "Hello world"));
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
    assert!(matches!(
        model.next().await,
        Some(ModelChunk::BlockStart(_))
    ));
    assert!(
        matches!(model.next().await, Some(ModelChunk::TextDelta { block_index:0, text }) if text == " second")
    );
    assert!(
        matches!(model.next().await, Some(ModelChunk::TextDelta { block_index:1, text }) if text == "first")
    );
    assert!(matches!(
        model.next().await,
        Some(ModelChunk::BlockCompleted { block_index: 1, .. })
    ));
    assert!(matches!(
        model.next().await,
        Some(ModelChunk::BlockCompleted { block_index: 0, .. })
    ));
    assert!(
        matches!(model.next().await, Some(ModelChunk::Finish(Ok(ModelReply { action: ModelAction::Final(text), .. }))) if text == "first second")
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
    assert!(matches!(output.as_slice(), [ModelChunk::BlockStart(_),
        ModelChunk::BlockCompleted { block: ModelContentBlock::ToolUse { id, .. }, .. },
        ModelChunk::Finish(Ok(ModelReply { action: ModelAction::TextTool(call), .. }))
    ] if id == "call_1" && call.call_id == "call_1"));
    for forbidden in [
        chunks(body(&events[..1]), &state, context()),
        chunks(body(&events), &[], context()),
    ] {
        assert!(matches!(
            forbidden.collect::<Vec<_>>().await.as_slice(),
            [ModelChunk::Finish(Err(_))]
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
            [ModelChunk::Finish(Err(error))] if error.public_code() == "quota_exhausted"
        ));
    }
    let error = decode(br#"{"error":{"message":"Account credits exhausted"}}"#, &[]).unwrap_err();
    assert_eq!(error.public_code(), "quota_exhausted");
}

#[tokio::test]
async fn a_failed_or_truncated_stream_has_one_failed_terminal() {
    let error = json!({"type":"response.failed","response":{"status":"failed","error":{"code":"rate_limit_exceeded"}}});
    let output: Vec<_> = chunks(body(&[error]), &[], context()).collect().await;
    assert!(matches!(
        output.as_slice(),
        [ModelChunk::Finish(Err(ModelFailure {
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
        events.extend(event);
        let output: Vec<_> = chunks(body(&events), &[], context()).collect().await;
        assert!(matches!(
            output.as_slice(),
            [
                ModelChunk::BlockStart(_),
                ModelChunk::TextDelta { .. },
                ModelChunk::Finish(Err(_))
            ]
        ));
    }
}

#[test]
fn successful_http_status_does_not_mask_json_error_envelope() {
    let error = decode(br#"{"error":{"code":"rate_limit_exceeded"}}"#, &[]).unwrap_err();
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
    assert!(matches!(
        output.next().await,
        Some(ModelChunk::BlockStart(_))
    ));
    cancel.cancel();
    assert!(matches!(
        output.next().await,
        Some(ModelChunk::Finish(Err(ModelFailure {
            category: ErrorCategory::Cancelled,
            usage: None,
            ..
        })))
    ));
    assert!(output.next().await.is_none());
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
        ModelChunk::BlockStart(_), ModelChunk::TextDelta { .. },
        ModelChunk::BlockCompleted { block: ModelContentBlock::Text { .. }, .. },
        ModelChunk::Finish(Ok(ModelReply { action:ModelAction::Final(text), .. }))
    ] if text == "partial"));
}
