use super::*;
use core_contracts::{CancellationToken, ModelFailureDetail, ModelRef};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallPurpose, Chunk, ChunkStream, CodecHandle, ContentBlock,
    CoreError, LlmRuntimeApi, MessageContent, ModelContextWindow, ModelInfo, ModelTargetOptions,
    PrepareCallOptions, PreparedCall, PreparedCallBackend, PreparedCompletion, ProtocolCodec,
    ProtocolProfile, RetryHint, Role, RuntimeFuture, SystemBlock,
};
use std::num::NonZeroU32;

struct FixtureDispatch<F>(Mutex<Option<F>>);

impl<F> PreparedCallBackend for FixtureDispatch<F>
where
    F: FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
{
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        let dispatch = self.0.lock().unwrap().take().expect("one dispatch");
        dispatch(input)
    }

    fn complete(&self, _: AdapterCall) -> PreparedCompletion<'_> {
        panic!("the agent loop must read the stream")
    }
}

#[derive(Clone)]
struct StreamingRuntime {
    chunks: Arc<Mutex<Option<Vec<Chunk>>>>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl StreamingRuntime {
    fn new(chunks: Vec<Chunk>) -> Self {
        Self {
            chunks: Arc::new(Mutex::new(Some(chunks))),
            events: Arc::default(),
        }
    }
}

impl KernelModelProvider for StreamingRuntime {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        panic!("the configured model runtime should dispatch the turn");
    }
}

impl TurnModelRuntime for StreamingRuntime {
    fn bind(&self, _: &KernelModelRequest<'_>, _: CallContext) -> Box<dyn LlmRuntimeApi + '_> {
        Box::new(self.clone())
    }
}

impl LlmRuntimeApi for StreamingRuntime {
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        signal: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move {
            assert!(options.is_none());
            assert!(!signal.unwrap().is_cancelled());
            self.events.lock().unwrap().push("prepare");
            let events = Arc::clone(&self.events);
            let chunks = self.chunks.lock().unwrap().take().unwrap();
            Ok(PreparedCall::new(
                ModelInfo {
                    model: ModelRef {
                        provider_id: "test-provider".into(),
                        model_id: "test-model".into(),
                    },
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: NonZeroU32::MIN,
                },
                None,
                FixtureDispatch(Mutex::new(Some(move |input: AdapterCall| -> ChunkStream {
                    assert_eq!(input.purpose, CallPurpose::Primary);
                    assert!(!input.signal.is_cancelled());
                    assert_eq!(input.params.max_tokens, Some(100));
                    assert_eq!(
                        input.system,
                        [SystemBlock {
                            text: "instructions".into(),
                            cache_control: None,
                        }],
                    );
                    assert_eq!(
                        input.messages,
                        [
                            AdapterMessage {
                                role: Role::User,
                                content: MessageContent::Blocks(vec![ContentBlock::Extension {
                                    block_type: "kernel.retrieved_context".into(),
                                    payload: serde_json::json!("retrieved"),
                                }]),
                            },
                            AdapterMessage {
                                role: Role::User,
                                content: MessageContent::Blocks(vec![ContentBlock::Extension {
                                    block_type: "kernel.system".into(),
                                    payload: serde_json::json!("additional instructions"),
                                }]),
                            },
                            AdapterMessage {
                                role: Role::User,
                                content: MessageContent::Text("summarize".into()),
                            },
                        ],
                    );
                    events.lock().unwrap().push("dispatch");
                    Box::pin(stream::iter(chunks).inspect(move |chunk| {
                        if matches!(chunk, Chunk::Finish(_)) {
                            events.lock().unwrap().push("finish");
                        }
                    }))
                }))),
            ))
        })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        panic!("the streaming model step should not query the context window");
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        panic!("a turn should not register codecs");
    }
}

fn streaming_input() -> KernelTurnInput {
    KernelTurnInput {
        messages: vec![
            KernelMessage::System("instructions".into()),
            KernelMessage::RetrievedContext("retrieved".into()),
            KernelMessage::System("additional instructions".into()),
            KernelMessage::User("summarize".into()),
        ],
    }
}

#[tokio::test]
async fn forwards_a_delta_before_terminal_and_accounts_for_failed_stream_usage() {
    let runtime = StreamingRuntime::new(vec![
        Chunk::TextDelta {
            block_index: 0,
            text: "partial".into(),
        },
        Chunk::Finish(Err(ModelFailure::from_detail(
            ModelFailureDetail::Overloaded,
        )
        .with_usage(Some(ModelUsage {
            input_tokens: 5,
            output_tokens: 2,
            cost_micros: 3,
            ..ModelUsage::default()
        }))
        .into())),
    ]);
    let mut ctx = context();
    let events = Arc::clone(&runtime.events);
    ctx.call.set_transient_sink(move |update| {
        if let TransientUpdate::Token(text) = update {
            assert_eq!(text, "partial");
            events.lock().unwrap().push("delta");
        }
    });
    let mut turn = running(2, 0);
    let error = Kernel::text_only(&runtime)
        .with_model_runtime(&runtime)
        .run_turn(&mut turn, streaming_input(), &ctx)
        .await
        .unwrap_err();

    assert_eq!(error.model_error().unwrap().code, "overloaded");
    assert_eq!(error.usage.input_tokens, 5);
    assert_eq!(error.usage.output_tokens, 2);
    assert_eq!(error.usage.cost_micros, 3);
    assert_eq!(turn.budget.used_steps, 1);
    assert_eq!(
        *runtime.events.lock().unwrap(),
        ["prepare", "dispatch", "delta", "finish"],
    );
}

#[tokio::test]
async fn a_model_stream_without_finish_is_truncated() {
    let runtime = StreamingRuntime::new(vec![Chunk::TextDelta {
        block_index: 0,
        text: "partial".into(),
    }]);
    let mut turn = running(2, 0);
    let error = Kernel::text_only(&runtime)
        .with_model_runtime(&runtime)
        .run_turn(&mut turn, streaming_input(), &context())
        .await
        .unwrap_err();

    assert_eq!(error.model_error().unwrap().code, "truncated");
    assert_eq!(error.usage.output_tokens, 0);
    assert_eq!(turn.budget.used_steps, 1);
}
