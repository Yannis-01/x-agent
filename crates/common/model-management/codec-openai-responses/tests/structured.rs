use agent_codec_openai_responses::OpenAiResponsesCodec;
use futures_util::StreamExt;
use model_access_contracts::inference::*;
use serde_json::{Value, json};
use std::sync::Arc;
struct NoTransport;
impl Transport for NoTransport {
    fn send<'a>(
        &'a self,
        _: EncodedRequest,
        _: &'a TimerSet,
        _: &'a CancellationToken,
    ) -> TransportFuture<'a> {
        unreachable!()
    }
}
fn item(idx: usize, name: &str, input: Value) -> Value {
    json!({"id":format!("fc_{idx}"),"type":"function_call","call_id":format!("call_{idx}"),"name":name,"arguments":input.to_string(),"status":"completed"})
}
fn request() -> AdapterCall {
    AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("test".into()),
        }],
        system: vec![],
        tools: vec![ToolSchema {
            name: "Read".into(),
            description: None,
            input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
            cache_control: None,
            allowed_callers: None,
            defer_loading: None,
            eager_input_streaming: None,
            strict: None,
        }],
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: core_contracts::CancellationToken::new(),
    }
}
#[test]
fn fixed_tools_keep_serial_dispatch_and_honor_explicit_format() {
    let mut call = request();
    let name = tool_execution_contracts::services::text_tool_name(
        core_contracts::TextOperation::Uppercase,
    );
    call.tools[0].name = name.into();
    let codec = OpenAiResponsesCodec::new(ProtocolProfile::openai_responses());
    let mut ctx = EncodeContext {
        model: "fixture".into(),
        capabilities: Default::default(),
        controls: Default::default(),
        max_output_tokens: Some(42),
    };
    ctx.controls.output_format = Some(JsonFormat(json!({"type":"json_object"})));
    ctx.controls.tool_choice = Some(ToolChoice::Tool {
        name: name.into(),
        disable_parallel_tool_use: None,
    });
    let bytes = codec.encode(&call, &ctx).ok().unwrap().body;
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["parallel_tool_calls"], false);
    assert_eq!(body["text"]["format"]["type"], "json_object");
    assert_eq!(body["tool_choice"], json!({"type":"function","name":name}));
    ctx.controls.tool_choice = Some(ToolChoice::Any {
        disable_parallel_tool_use: Some(false),
    });
    assert!(codec.encode(&call, &ctx).is_err());
}

#[test]
fn parallel_results_pair_by_call_id_and_keep_declared_schema() {
    let mut call = request();
    let codec = OpenAiResponsesCodec::for_call(ProtocolProfile::openai_responses(), &call);
    let ctx = EncodeContext {
        model: "fixture".into(),
        capabilities: Default::default(),
        controls: Default::default(),
        max_output_tokens: Some(42),
    };
    call.messages[0].content = MessageContent::Blocks(vec![
        ContentBlock::Extension {
            block_type: "context.attachment".into(),
            payload: json!({"content":"file text"}),
        },
        ContentBlock::Extension {
            block_type: "context.attachment".into(),
            payload: json!({"metadata":true}),
        },
    ]);
    let tool = |id: &str| ContentBlock::ToolUse {
        id: id.into(),
        name: "Read".into(),
        input: json!({"path":id}),
        caller: None,
        cache_control: None,
    };
    let result = |id: &str| AdapterMessage {
        role: Role::User,
        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: Some(MessageContent::Text("ok".into())),
            is_error: Some(false),
            cache_control: None,
        }]),
    };
    call.messages.push(AdapterMessage {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![
            ContentBlock::Extension {
                block_type: "metadata".into(),
                payload: json!({"ignored":1}),
            },
            tool("a"),
            tool("b"),
        ]),
    });
    call.messages.push(result("b"));
    assert!(codec.encode(&call, &ctx).is_err());
    call.messages.push(result("a"));
    let bytes = codec.encode(&call, &ctx).ok().unwrap().body;
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["input"].as_array().unwrap().len(), 5);
    assert_eq!(body["input"][0]["content"], "file text");
    assert_eq!(body["max_output_tokens"], 42);
    assert_eq!(body["tools"][0]["parameters"], call.tools[0].input_schema);
    assert_eq!(body["parallel_tool_calls"], true);
    assert_eq!(
        body["input"][2]["arguments"],
        json!({"path":"b"}).to_string()
    );
    assert_eq!(body["input"][3]["call_id"], "b");
    assert_eq!(body["input"][4]["call_id"], "a");
    call.messages.push(result("orphan"));
    assert!(codec.encode(&call, &ctx).is_err());
}

#[tokio::test]
async fn validates_every_call_before_delivering_any_tool_in_json_or_sse() {
    let call = request();
    let codec = OpenAiResponsesCodec::for_call(ProtocolProfile::openai_responses(), &call);
    let read = item(1, "Read", json!({"path":"a"}));
    let second = item(2, "Read", json!({"path":"b"}));
    let text = json!({"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"ok"}]});
    let mut broken = second.clone();
    broken["arguments"] = json!("{");
    for (valid, output) in [
        (true, json!([text, read, second])),
        (false, json!([read, item(2, "Unknown", json!({}))])),
        (false, json!([read, read])),
        (false, json!([read, broken])),
        (false, json!([read, item(2, "Read", json!([]))])),
    ] {
        let r = json!({"id":"resp","model":"fixture","status":"completed","output":output,"usage":{"input_tokens":2,"output_tokens":3,"total_tokens":5}});
        for streaming in [false, true] {
            let fc = FrameStream {
                status_code: Some(200),
                frames: Box::pin(futures_util::stream::iter([Ok(Frame {
                    event: None,
                    data: if streaming {
                        json!({"type":"response.completed","response":r})
                    } else {
                        r.clone()
                    }
                    .to_string()
                    .into_bytes(),
                })])),
            };
            let dc = decode_context(&call, streaming);
            let out = codec.decode_structured(fc, &dc).collect::<Vec<_>>().await;

            let count = out
                .iter()
                .filter(|chunk| {
                    matches!(
                        chunk,
                        Ok(Chunk::BlockCompleted {
                            block: ContentBlock::ToolUse { .. },
                            ..
                        })
                    )
                })
                .count();
            if valid {
                assert_eq!(count, 2);
                assert!(
                    matches!(out.last(),Some(Ok(Chunk::Finish(Ok(reply)))) if reply.finish==StopReason::ToolUse && reply.usage.input_tokens==2 && matches!(reply.content.as_slice(),[ContentBlock::Text{..},ContentBlock::ToolUse{id,..},ContentBlock::ToolUse{id:other,..}] if id=="call_1" && other=="call_2"))
                );
            } else {
                assert_eq!(count, 0);
                assert!(matches!(out.last(), Some(Ok(Chunk::Finish(Err(_))))));
            }
        }
    }
}

fn decode_context(call: &AdapterCall, streaming: bool) -> DecodeContext {
    DecodeContext {
        streaming,
        capabilities: Default::default(),
        header: BlockHeader {
            attempt_id: 0,
            message_id: None,
            model_request_id: None,
            generation: None,
            resolved_model_id: "fixture".into(),
            resolved_model_name: None,
            logical_model_id: None,
            logical_model_name: None,
        },
        signal: call.signal.clone(),
        transport: Arc::new(NoTransport),
    }
}

#[tokio::test]
async fn declared_tools_and_summary_round_trip_json_and_interleaved_sse() {
    for streaming in [false, true] {
        let mut call = request();
        let names = ["Read", "Write", "Bash", "mcp__fixture__echo"];
        call.tools = names
            .iter()
            .map(|name| ToolSchema {
                name: (*name).into(),
                ..call.tools[0].clone()
            })
            .collect();
        let codec = OpenAiResponsesCodec::for_call(ProtocolProfile::openai_responses(), &call);
        let mut output = vec![
            json!({"type":"reasoning","id":"r","summary":[{"type":"summary_text","text":"plan"}],"encrypted_content":"hidden"}),
        ];
        output.extend(
            names
                .iter()
                .enumerate()
                .map(|(i, name)| item(i, name, json!({"path":i.to_string()}))),
        );
        let response = json!({"id":"resp","status":"completed","output":output,"usage":{"input_tokens":5,"output_tokens":2}});
        let mut frames = vec![];
        if streaming {
            for i in [3, 1, 2, 0] {
                frames.push(json!({"type":"response.function_call_arguments.delta","output_index":i+1,"item_id":format!("fc_{i}"),"delta":"{"}));
            }
            frames.push(json!({"type":"response.reasoning_summary_text.delta","item_id":"r","output_index":0,"summary_index":0,"delta":"pl"}));
            frames.push(json!({"type":"response.completed","response":response}));
        } else {
            frames.push(response);
        }
        let source = FrameStream {
            status_code: Some(200),
            frames: Box::pin(futures_util::stream::iter(frames.into_iter().map(
                |frame| {
                    Ok(Frame {
                        event: None,
                        data: frame.to_string().into_bytes(),
                    })
                },
            ))),
        };
        let chunks = codec
            .decode_structured(source, &decode_context(&call, streaming))
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            chunks
                .iter()
                .any(|c| matches!(c, Ok(Chunk::ReasoningDelta { .. }))),
            streaming
        );
        let Some(Ok(Chunk::Finish(Ok(reply)))) = chunks.last() else {
            panic!("expected complete tools")
        };
        assert_eq!(reply.finish, StopReason::ToolUse);
        assert_eq!(reply.content.len(), 5);
        assert!(
            matches!(&reply.content[0],ContentBlock::Thinking{thinking,signature:None} if thinking=="plan")
        );
        call.messages.push(AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(reply.content.clone()),
        });
        for i in [2, 0, 3, 1] {
            call.messages.push(AdapterMessage {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                    tool_use_id: format!("call_{i}"),
                    content: Some(MessageContent::Text(if i == 2 {
                        "tool error".into()
                    } else {
                        i.to_string()
                    })),
                    is_error: Some(i == 2),
                    cache_control: None,
                }]),
            });
        }
        let ctx = EncodeContext {
            model: "fixture".into(),
            capabilities: Default::default(),
            controls: Default::default(),
            max_output_tokens: None,
        };
        let request = codec.encode(&call, &ctx).ok().unwrap();
        let wire: Value = serde_json::from_slice(&request.body).unwrap();
        let input = wire["input"].as_array().unwrap();
        assert_eq!(input.len(), 9);
        for (i, name) in names.iter().enumerate() {
            assert_eq!(input[i + 1]["name"], *name);
            assert_eq!(input[i + 1]["call_id"], format!("call_{i}"));
        }
        assert_eq!(
            input[5],
            json!({"type":"function_call_output","call_id":"call_2","output":"tool error"})
        );
        assert!(!wire.to_string().contains("hidden"));
        assert!(!wire.to_string().contains("plan"));
    }
}
