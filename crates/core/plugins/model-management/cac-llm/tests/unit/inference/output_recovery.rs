//! 使用真实 Cordis waterfall 和 LlmRuntimeService，只替换上游模型。
use super::*;
use agent_runtime_contracts::execution_and_scheduling::{Continuation, TurnSummary};
use agent_runtime_contracts::services::execution_and_scheduling::LoopContinuationInput;
use model_access_contracts::inference::ToolCallDelta;

struct OutputAdapter;
impl ModelAdapter for OutputAdapter {
    fn model_capabilities(&self) -> ModelCapabilities {
        let mut caps = ModelCapabilities::default();
        caps.protocol.thinking = core_contracts::ThinkingSupport::Adaptive;
        caps
    }
    fn protocol_profile(&self) -> Option<&str> {
        Some("openai-chat")
    }

    fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
        unreachable!("Agent calls use structured decoding")
    }

    fn stream_structured(
        &self,
        call: AdapterCall,
        _: CallContext,
        limit: u64,
    ) -> Result<ChunkStream, ErrorCategory> {
        let MessageContent::Text(kind) = &call.messages[0].content else {
            panic!("expected fixture")
        };
        // 请求覆盖项在轮询流时生效，和实际 HTTPS 编码时机一致。
        if kind == "effort" {
            return Ok(Box::pin(futures_util::stream::once(async {
                Chunk::Finish(Ok(ModelReply {
                    message_id: None,
                    usage: ModelUsage::default(),
                    finish: StopReason::EndTurn,
                    content: vec![ContentBlock::Text {
                        text: RequestOverrides::current()
                            .reasoning_effort
                            .unwrap_or_default(),
                        citations: None,
                        cache_control: None,
                    }],
                }))
            })));
        }
        let mut chunks = vec![];
        let content = match kind.as_str() {
            "empty" => vec![],
            "thinking" => vec![ContentBlock::Thinking {
                thinking: "plan".into(),
                signature: None,
            }],
            "snapshot_tool" => {
                chunks.push(agent_model_inference_support::tools::truncated_tool_call());
                vec![]
            }
            "tool" => {
                chunks.push(Chunk::ToolCallDelta {
                    block_index: 2,
                    delta: ToolCallDelta {
                        id: Some("call".into()),
                        name: Some("Write".into()),
                        partial_json: "{".into(),
                    },
                });
                vec![]
            }
            _ => vec![ContentBlock::Text {
                text: limit.to_string(),
                citations: None,
                cache_control: None,
            }],
        };
        chunks.push(Chunk::Finish(Ok(ModelReply {
            message_id: None,
            content,
            finish: if kind == "done" {
                StopReason::EndTurn
            } else {
                StopReason::MaxTokens
            },
            usage: ModelUsage {
                input_tokens: 7,
                output_tokens: 3,
                ..Default::default()
            },
        })));
        Ok(Box::pin(futures_util::stream::iter(chunks)))
    }
}

async fn setup(host: &Context, run: &str) {
    let catalog = crate::model_catalog(
        model("session"),
        vec![ModelProviderInfo {
            id: "test".into(),
            name: "test".into(),
            models: vec!["session".into()],
            default_model: "session".into(),
        }],
        BTreeMap::from([(
            model("session"),
            Arc::new(OutputAdapter) as Arc<dyn ModelAdapter>,
        )]),
    );
    host.plugin(crate::LlmRuntimePlugin::for_fixed_catalog(catalog), ())
        .await
        .unwrap();
    start(host, run, AgentPresenter::default()).await;
    prompt(host, run, run).await;
}

async fn pre(host: &Context, run: &str, turn: &str, limit: Option<u64>) -> Option<u64> {
    let args = ev::LoopLlmRequestPreArgs {
        session_id: "s".into(),
        run_id: run.into(),
        turn_id: turn.into(),
        request: ev::LoopLlmRequestView {
            request_id: format!("request-{turn}").into(),
            query_source: "sdk".into(),
            model: None,
            system_prompt: vec![],
            messages: vec![],
            tools: vec![],
            options: ev::LoopLlmOptions {
                max_output_tokens: limit,
            },
        },
    };
    host.waterfall::<ev::LoopLlmRequestPreWaterfall, _, _>(args, |args| async move {
        Ok(ev::LoopLlmRequestPreOutput {
            request: Some(args.request),
            ..Default::default()
        })
    })
    .await
    .unwrap()
    .request
    .unwrap()
    .options
    .max_output_tokens
}

fn runtime_context(run: &str) -> CallContext {
    let mut context = invocation(run);
    // 与实际 Agent Runtime 同序：bind 时 request_id 回退到 run_id，pre 中才有逻辑请求号。
    context.subject_id = "agent_runtime".into();
    context.request_id = run.into();
    context
}

async fn invoke(
    host: &Context,
    context: CallContext,
    kind: &str,
    purpose: CallPurpose,
    limit: Option<u64>,
) -> Result<ModelReply, CallFailure> {
    let mut input = call(7);
    input.messages[0].content = MessageContent::Text(kind.into());
    input.purpose = purpose;
    let options = limit.map(|limit| {
        let mut controls = CallControls::default();
        controls.max_output_tokens_override = Some(limit as u32);
        PrepareCallOptions {
            target: None,
            controls: Some(controls),
        }
    });
    host.get::<LlmRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move {
            let bound = service.bind(context.clone(), None).unwrap();
            let prepared = SessionModelFallback::Initial
                .scope(&context, bound.prepare_call(options, None))
                .await
                .unwrap();
            prepared.complete(input).await
        })
        .await
        .unwrap()
}

async fn decide(host: &Context, run: &str, turn: &str) -> Continuation {
    let input = LoopContinuationInput {
        session_id: "s".into(),
        run_id: run.into(),
        turn: TurnSummary {
            turn_id: turn.into(),
            succeeded: true,
            model_submitted: true,
            ..Default::default()
        },
        turn_count: 1,
        tool_call_count: 0,
        error: None,
    };
    host.waterfall::<ev::LoopContinuationWaterfall, _, _>(input, |_| async {
        Ok(Continuation::default())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn partial_output_continues_at_most_three_times_then_fails_with_usage() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    setup(&host, "r").await;
    for turn in ["first", "second", "third", "last"] {
        let limit = pre(&host, "r", turn, None).await;
        assert_eq!(limit, (turn != "first").then_some(64_000));
        let result = invoke(
            &host,
            runtime_context("r"),
            "partial",
            CallPurpose::Primary,
            limit,
        )
        .await;
        let decision = decide(&host, "r", turn).await;
        if turn == "last" {
            let failure = result.unwrap_err();
            assert_eq!(failure.category, ErrorCategory::ResourceExhausted);
            assert_eq!(failure.usage.unwrap().output_tokens, 3);
            assert!(!decision.is_continue);
        } else {
            let reply = result.unwrap();
            assert_eq!(reply.finish, StopReason::MaxTokens);
            assert!(decision.is_continue && decision.input.is_some());
            assert!(!decide(&host, "r", turn).await.is_continue);
        }
    }
}

#[tokio::test]
async fn tool_recovery_preserves_explicit_limit_and_success_resets_budget() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    setup(&host, "r").await;
    pre(&host, "r", "tool", None).await;
    invoke(
        &host,
        runtime_context("r"),
        "tool",
        CallPurpose::Primary,
        None,
    )
    .await
    .unwrap();
    let decision = decide(&host, "r", "tool").await;
    assert_eq!(decision.reason, "truncated_tool_call");
    assert!(decision.input.unwrap().contains("重新生成"));
    let limit = pre(&host, "r", "next", Some(8192)).await;
    assert_eq!(limit, Some(8192));
    let reply = invoke(
        &host,
        runtime_context("r"),
        "done",
        CallPurpose::Primary,
        limit,
    )
    .await
    .unwrap();
    assert!(matches!(reply.content.as_slice(),[ContentBlock::Text{text,..}] if text=="8192"));
    assert!(!decide(&host, "r", "next").await.is_continue);
    assert_eq!(pre(&host, "r", "new", None).await, None);
    invoke(
        &host,
        runtime_context("r"),
        "snapshot_tool",
        CallPurpose::Primary,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        decide(&host, "r", "new").await.reason,
        "truncated_tool_call"
    );
}

#[tokio::test]
async fn empty_limit_retries_without_prompt_twice() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    setup(&host, "r").await;
    for turn in ["a", "b", "c"] {
        assert_eq!(pre(&host, "r", turn, None).await, None);
        let result = invoke(
            &host,
            runtime_context("r"),
            "empty",
            CallPurpose::Primary,
            None,
        )
        .await;
        let decision = decide(&host, "r", turn).await;
        assert_eq!(decision.is_continue, turn != "c");
        assert!(decision.input.is_none());
        assert_eq!(result.is_ok(), turn != "c");
    }
}

#[tokio::test]
async fn only_matching_primary_request_can_continue_and_abort_clears_pending_state() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    setup(&host, "r").await;
    start(&host, "other", AgentPresenter::default()).await;
    prompt(&host, "other", "other").await;
    pre(&host, "r", "a", None).await;
    pre(&host, "other", "a", None).await;
    let mut single = runtime_context("r");
    single.enforce_model_single_shot();
    invoke(&host, single, "partial", CallPurpose::Primary, None)
        .await
        .unwrap();
    assert!(!decide(&host, "r", "a").await.is_continue);
    invoke(
        &host,
        runtime_context("r"),
        "partial",
        CallPurpose::Title,
        None,
    )
    .await
    .unwrap();
    invoke(
        &host,
        invocation("r"),
        "partial",
        CallPurpose::Primary,
        None,
    )
    .await
    .unwrap();
    assert!(!decide(&host, "r", "a").await.is_continue);
    invoke(
        &host,
        runtime_context("r"),
        "partial",
        CallPurpose::Primary,
        None,
    )
    .await
    .unwrap();
    assert!(!decide(&host, "other", "a").await.is_continue);
    assert!(!decide(&host, "r", "stale").await.is_continue);
    complete(&host, "r", "r", true);
    assert!(!decide(&host, "r", "a").await.is_continue);
}

#[tokio::test]
async fn thinking_only_reduces_supported_effort_for_one_recovery_call() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    setup(&host, "other").await;
    start(
        &host,
        "r",
        AgentPresenter {
            effort: Some(AgentPresenterEffort::Name("high".into())),
            ..Default::default()
        },
    )
    .await;
    prompt(&host, "r", "r").await;
    pre(&host, "r", "a", None).await;
    invoke(
        &host,
        runtime_context("r"),
        "thinking",
        CallPurpose::Primary,
        None,
    )
    .await
    .unwrap();
    let decision = decide(&host, "r", "a").await;
    assert!(decision.is_continue && decision.input.is_some());
    for (turn, expected) in [("b", "low"), ("c", "high")] {
        let limit = pre(&host, "r", turn, None).await;
        let reply = invoke(
            &host,
            runtime_context("r"),
            "effort",
            CallPurpose::Primary,
            limit,
        )
        .await
        .unwrap();
        assert!(
            matches!(reply.content.as_slice(), [ContentBlock::Text{text,..}] if text==expected),
            "{reply:?}"
        );
        assert!(!decide(&host, "r", turn).await.is_continue);
    }
}
