use super::*;
use core_contracts::{ModelAdapter, ModelChunkStream, ModelProviderInfo, ModelUsage};
use model_access_contracts::inference::{AdapterMessage, CallMetadata, ContentBlockType};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "inference/agent_loop.rs"]
mod agent_loop;

const CODECS: CodecRegistry = CodecRegistry {
    contains: |profile| profile == "openai-chat",
    register: |_, _| panic!("this fixture does not register codecs"),
};

#[tokio::test]
async fn prepared_turn_stream_keeps_pinned_budget_and_failed_usage() {
    struct TurnFixture;

    impl ModelAdapter for TurnFixture {
        fn protocol_profile(&self) -> Option<&str> {
            Some("openai-chat")
        }

        fn stream<'a>(
            &'a self,
            request: KernelModelRequest<'a>,
            _: CallContext,
        ) -> ModelChunkStream<'a> {
            assert!(matches!(request.messages, [KernelMessage::User(text)] if text == "question"));
            assert_eq!(request.remaining_tokens, 11);
            assert_eq!(RequestOverrides::current().max_output_tokens, None);
            assert_eq!(request.remaining_cost_micros, 23);
            Box::pin(futures_util::stream::iter([
                ModelChunk::Start(core_contracts::ModelStreamHeader {
                    message_id: Some("upstream-request".into()),
                    model_id: Some("upstream-model".into()),
                }),
                ModelChunk::TextDelta {
                    block_index: 0,
                    text: "partial".into(),
                },
                ModelChunk::Finish(Err(ModelFailure::from_detail(
                    ModelFailureDetail::ContextWindowExceeded,
                )
                .with_usage(Some(ModelUsage {
                    input_tokens: 9,
                    ..Default::default()
                })))),
            ]))
        }
    }

    let model = ModelRef {
        provider_id: Some("test".into()),
        model_id: "model".into(),
    };
    let adapter: Arc<dyn ModelAdapter> = Arc::new(TurnFixture);
    let catalog = crate::model_catalog(
        model.clone(),
        vec![ModelProviderInfo {
            id: model.provider_id.clone().unwrap(),
            name: "test".into(),
            models: vec![model.model_id.clone()],
            default_model: model.model_id.clone(),
        }],
        BTreeMap::from([(model.clone(), adapter)]),
    );
    let provider = catalog.resolve(&model).unwrap();
    let request = KernelModelRequest {
        messages: &[KernelMessage::User("question".into())],
        remaining_tokens: 11,
        remaining_cost_micros: 23,
    };
    let mut context = runtime(&catalog).context;
    context.set_transient_sink(|update| {
        assert!(!matches!(update, core_contracts::TransientUpdate::Token(_)));
    });
    let bound = ScopedModelRuntime::for_turn(&provider, &request, context, CODECS, None);
    let prepared = bound.prepare_call(None, None).await.unwrap();
    let mut input = call(1);
    input.purpose = CallPurpose::Primary;
    let mut stream = prepared.stream(input);
    let Some(Chunk::Start(header)) = stream.next().await else {
        panic!("expected an upstream message header");
    };
    assert_eq!(header.model_request_id.as_deref(), Some("upstream-request"));
    assert!(uuid::Uuid::parse_str(header.message_id.as_deref().unwrap()).is_ok());
    assert_eq!(header.resolved_model_id, "upstream-model");
    assert_eq!(header.logical_model_id.as_deref(), Some("model"));
    assert!(matches!(
        stream.next().await,
        Some(Chunk::BlockStart {
            block_index: 0,
            r#type: ContentBlockType::Text,
        })
    ));
    assert!(matches!(
        stream.next().await,
        Some(Chunk::TextDelta { block_index: 0, text }) if text == "partial"
    ));
    let Some(Chunk::Finish(Err(failure))) = stream.next().await else {
        panic!("expected a terminal failure after the text delta");
    };
    assert_eq!(failure.to_public_error().code, "context_window_exceeded");
    assert_eq!(failure.usage.unwrap().input_tokens, 9);
    assert!(stream.next().await.is_none());
}

struct FakeModel {
    sends: Arc<AtomicUsize>,
    capabilities: ModelCapabilities,
    profile: Option<&'static str>,
}

impl ModelAdapter for FakeModel {
    fn protocol_profile(&self) -> Option<&str> {
        self.profile
    }

    fn model_capabilities(&self) -> ModelCapabilities {
        self.capabilities.clone()
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        _: CallContext,
    ) -> ModelChunkStream<'a> {
        self.sends.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.remaining_tokens, 32);
        Box::pin(futures_util::stream::iter([ModelChunk::Finish(Ok(
            core_contracts::ModelReply {
                action: ModelAction::Final("answer".into()),
                usage: ModelUsage::default(),
            },
        ))]))
    }
}

fn fixture(modalities: Vec<Modality>) -> (LlmRuntime, ModelRef, Arc<AtomicUsize>) {
    fixture_with_profile(modalities, None)
}

fn fixture_with_profile(
    modalities: Vec<Modality>,
    profile: Option<&'static str>,
) -> (LlmRuntime, ModelRef, Arc<AtomicUsize>) {
    configured_fixture(
        ModelCapabilities {
            context_window: Some(128),
            max_output_tokens: Some(32),
            input_modalities: Some(modalities),
            ..Default::default()
        },
        profile,
    )
}

fn configured_fixture(
    capabilities: ModelCapabilities,
    profile: Option<&'static str>,
) -> (LlmRuntime, ModelRef, Arc<AtomicUsize>) {
    let model = ModelRef {
        provider_id: Some("test".into()),
        model_id: "org/model".into(),
    };
    let sends = Arc::new(AtomicUsize::new(0));
    let adapter: Arc<dyn ModelAdapter> = Arc::new(FakeModel {
        sends: sends.clone(),
        capabilities,
        profile,
    });
    let catalog = crate::model_catalog(
        model.clone(),
        vec![ModelProviderInfo {
            id: model.provider_id.clone().unwrap(),
            name: "test provider".into(),
            models: vec![model.model_id.clone()],
            default_model: model.model_id.clone(),
        }],
        BTreeMap::from([(model.clone(), adapter)]),
    );
    (catalog, model, sends)
}

#[tokio::test(start_paused = true)]
async fn active_agent_stream_crosses_thirty_minutes_and_respects_explicit_limits() {
    use core_contracts::structured_model::CallBudget;
    struct SlowModel;
    impl ModelAdapter for SlowModel {
        fn protocol_profile(&self) -> Option<&str> {
            Some("openai-chat")
        }
        fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
            unreachable!()
        }
        fn stream_structured(
            &self,
            _: AdapterCall,
            _: CallContext,
            _: u64,
        ) -> Result<ChunkStream, ErrorCategory> {
            Ok(Box::pin(async_stream::stream! {
                for delay in [210; 10] {
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    yield Chunk::TextDelta { block_index: 0, text: "x".into() };
                }
                yield Chunk::Finish(Ok(ModelReply {
                    message_id: None,
                    content: vec![ContentBlock::Text { text: "x".repeat(10), citations: None, cache_control: None }],
                    usage: ModelUsage::default(),
                    finish: StopReason::EndTurn,
                }));
            }))
        }
    }
    let model = ModelRef {
        provider_id: Some("test".into()),
        model_id: "model".into(),
    };
    let adapter: Arc<dyn ModelAdapter> = Arc::new(SlowModel);
    let catalog = crate::model_catalog(
        model.clone(),
        vec![ModelProviderInfo {
            id: "test".into(),
            name: "test".into(),
            models: vec!["model".into()],
            default_model: "model".into(),
        }],
        BTreeMap::from([(model, adapter)]),
    );
    let mut api = runtime(&catalog).with_fixed_target(ModelTargetOptions {
        route: Some("test".into()),
        model_id: Some("model".into()),
    });
    api.context.session_id = Some("session".into());
    api.context.subject_id = "workspace-owner".into();
    api.context.deadline = Instant::now() + Duration::from_secs(3600);
    let original = api.context.deadline;
    let prepare =
        || SessionModelFallback::Initial.scope(&api.context, api.prepare_call(None, None));
    let mut limited = call(1);
    limited.budget = Some(CallBudget {
        deadline: Instant::now() + Duration::from_secs(30),
        max_attempts: NonZeroU32::MIN,
    });
    let result = prepare()
        .await
        .unwrap()
        .complete(limited)
        .await
        .unwrap_err();
    assert_eq!(result.category, ErrorCategory::Timeout);
    let started = tokio::time::Instant::now();
    let result = prepare().await.unwrap().complete(call(1)).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(started.elapsed() >= Duration::from_secs(2100));
    assert_eq!(api.context.deadline, original);
    let prepared = prepare().await.unwrap();
    api.context.cancellation_token.cancel();
    let failure = prepared.complete(call(1)).await.unwrap_err();
    assert_eq!(failure.category, ErrorCategory::Cancelled);
}

#[tokio::test]
async fn model_id_only_uses_first_visible_provider_and_preserves_explicit_routes() {
    let model_id = "org/model";
    let first = ModelRef {
        provider_id: Some("provider-a".into()),
        model_id: model_id.into(),
    };
    let second = ModelRef {
        provider_id: Some("provider-b".into()),
        model_id: model_id.into(),
    };
    let first_sends = Arc::new(AtomicUsize::new(0));
    let second_sends = Arc::new(AtomicUsize::new(0));
    let adapter = |sends| -> Arc<dyn ModelAdapter> {
        Arc::new(FakeModel {
            sends,
            capabilities: ModelCapabilities {
                max_output_tokens: Some(32),
                ..Default::default()
            },
            profile: None,
        })
    };
    let provider = |model: &ModelRef| ModelProviderInfo {
        id: model.provider_id.clone().unwrap(),
        name: model.provider_id.clone().unwrap(),
        models: vec![model.model_id.clone()],
        default_model: model.model_id.clone(),
    };
    let catalog = crate::model_catalog(
        second.clone(),
        vec![provider(&second), provider(&first)],
        BTreeMap::from([
            (first.clone(), adapter(first_sends.clone())),
            (second.clone(), adapter(second_sends.clone())),
        ]),
    );
    let options = |route: Option<&str>, model_id: &str| {
        Some(PrepareCallOptions {
            target: Some(ModelTargetOptions {
                route: route.map(str::to_owned),
                model_id: Some(model_id.to_owned()),
            }),
            controls: None,
        })
    };
    let global = runtime(&catalog);
    let prepared = global
        .prepare_call(options(None, model_id), None)
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, first);
    let chunks: Vec<_> = prepared.stream(call(1)).collect().await;
    assert!(matches!(chunks.last(), Some(Chunk::Finish(Ok(_)))));
    assert_eq!(first_sends.load(Ordering::Relaxed), 1);
    assert_eq!(second_sends.load(Ordering::Relaxed), 0);

    let explicit = global
        .prepare_call(options(Some("provider-b"), model_id), None)
        .await
        .unwrap();
    assert_eq!(explicit.model_info.model, second);
    assert!(matches!(
        global
            .prepare_call(options(Some("unknown"), model_id), None)
            .await,
        Err(MODEL_UNAVAILABLE)
    ));
    assert!(matches!(
        global
            .prepare_call(options(None, "missing-model"), None)
            .await,
        Err(MODEL_UNAVAILABLE)
    ));

    let scope = ModelRouteScope::new("owner", Some("project".into()));
    let _scope = catalog
        .register_scoped_adapters(&scope, Vec::new(), vec![first.provider_id.unwrap()])
        .unwrap();
    let scoped = ScopedModelRuntime::for_catalog(
        &catalog,
        None,
        Some(&scope),
        global.context.clone(),
        CODECS,
    );
    let prepared = scoped
        .prepare_call(options(None, model_id), None)
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, second);
    assert!(matches!(
        scoped
            .prepare_call(options(Some("provider-a"), model_id), None)
            .await,
        Err(MODEL_UNAVAILABLE)
    ));
}

#[tokio::test]
async fn missing_codec_fails_preparation_and_prepare_signal_cancels_unsent_call() {
    let (catalog, model, sends) =
        fixture_with_profile(vec![Modality::Text], Some("missing-fixture-codec"));
    let result = runtime(&catalog).prepare_call(None, None).await;
    assert!(matches!(
        result,
        Err(CoreError::Unavailable {
            code: PROTOCOL_PROFILE_UNREGISTERED
        })
    ));
    let provider = catalog.resolve(&model).unwrap();
    let request = KernelModelRequest {
        messages: &[KernelMessage::User("question".into())],
        remaining_tokens: 10,
        remaining_cost_micros: 0,
    };
    let bound =
        ScopedModelRuntime::for_turn(&provider, &request, runtime(&catalog).context, CODECS, None);
    assert!(matches!(
        bound.prepare_call(None, None).await,
        Err(CoreError::Unavailable {
            code: PROTOCOL_PROFILE_UNREGISTERED
        })
    ));
    assert_eq!(sends.load(Ordering::Relaxed), 0);

    let (catalog, _, sends) = fixture(vec![Modality::Text]);
    let signal = CancellationToken::new();
    let prepared = runtime(&catalog)
        .prepare_call(None, Some(signal.clone()))
        .await
        .unwrap();
    signal.cancel();
    let failure = prepared
        .complete(call(1))
        .await
        .unwrap_err()
        .into_kernel_failure();
    assert_eq!(failure.category, ErrorCategory::Cancelled);
    assert_eq!(sends.load(Ordering::Relaxed), 0);
}

fn runtime(catalog: &LlmRuntime) -> ScopedModelRuntime<'_> {
    ScopedModelRuntime::for_catalog(
        catalog,
        None,
        None,
        CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(10),
            "owner".into(),
        ),
        CODECS,
    )
}

fn call(input_token_count: u64) -> AdapterCall {
    let mut metadata = CallMetadata::default();
    metadata.input_token_count = Some(input_token_count);
    AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("question".into()),
        }],
        system: vec![],
        tools: vec![],
        metadata,
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    }
}

#[tokio::test]
async fn prepare_rejects_unsupported_request_constraints_before_dispatch() {
    use model_access_contracts::inference::{JsonFormat, ToolChoice};

    let (catalog, _, sends) = fixture_with_profile(vec![Modality::Text], Some("openai-chat"));
    let runtime = runtime(&catalog);
    let options = |controls| {
        Some(PrepareCallOptions {
            target: None,
            controls: Some(controls),
        })
    };

    let mut controls = CallControls::default();
    controls.tool_choice = Some(ToolChoice::None);
    assert_eq!(
        runtime.prepare_call(options(controls), None).await.err(),
        Some(CoreError::Unavailable {
            code: "TOOL_CHOICE_UNSUPPORTED"
        })
    );

    let mut controls = CallControls::default();
    controls.output_format = Some(JsonFormat(serde_json::json!({"type": "json_object"})));
    assert_eq!(
        runtime.prepare_call(options(controls), None).await.err(),
        Some(CoreError::Unavailable {
            code: "OUTPUT_FORMAT_UNSUPPORTED"
        })
    );

    let mut controls = CallControls::default();
    controls.stop = Some(vec![String::new()]);
    assert_eq!(
        runtime
            .prepare_call(options(controls.clone()), None)
            .await
            .err(),
        Some(CoreError::InvalidConfig)
    );
    controls.stop = Some(vec!["<END>".to_owned()]);
    assert_eq!(
        runtime.prepare_call(options(controls), None).await.err(),
        Some(CoreError::Unavailable {
            code: "STOP_SEQUENCES_UNSUPPORTED"
        })
    );
    assert_eq!(sends.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn parallel_control_requires_its_own_capability() {
    let mut capabilities = ModelCapabilities::default();
    capabilities.protocol.tool_choice = true;
    let (catalog, _, sends) = configured_fixture(capabilities, Some("openai-chat"));
    let mut controls = CallControls::default();
    controls.tool_choice = Some(ToolChoice::Auto {
        disable_parallel_tool_use: Some(true),
    });
    let options = PrepareCallOptions {
        target: None,
        controls: Some(controls),
    };
    assert_eq!(
        runtime(&catalog)
            .prepare_call(Some(options), None)
            .await
            .err(),
        Some(CoreError::Unavailable {
            code: "PARALLEL_TOOL_CALLS_UNSUPPORTED"
        })
    );
    assert_eq!(sends.load(Ordering::Relaxed), 0);
}

#[test]
fn chat_codec_encodes_custom_tool_history() {
    use model_access_contracts::inference::{EncodeContext, ToolSchema};
    use serde_json::json;

    let codec = agent_codec_openai_chat::OpenAiChatCodec::new(
        ProtocolProfile::openai_chat(),
        agent_codec_openai_chat::streaming::UsageMode::Strict,
    );
    let mut input = call(1);
    input.tools.push(ToolSchema {
        name: "echo".into(),
        description: None,
        input_schema: json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    });
    input.messages.extend([
        AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
                id: "call-1".into(),
                name: "echo".into(),
                input: json!({"command":"echo hello"}),
                caller: None,
                cache_control: None,
            }]),
        },
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: Some(MessageContent::Text("hello".into())),
                is_error: Some(false),
                cache_control: None,
            }]),
        },
    ]);
    let wire = codec
        .encode(
            &input,
            &EncodeContext {
                model: "org/model".into(),
                capabilities: Arc::new(ModelCapabilities::default()),
                controls: CallControls::default(),
                max_output_tokens: None,
            },
        )
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&wire.body).unwrap();
    assert_eq!(body["tools"][0]["function"]["name"], "echo");
    assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "call-1");
    assert_eq!(body["messages"][2]["tool_call_id"], "call-1");
    assert_eq!(body["messages"][2]["content"], "hello");
}

#[test]
fn fixed_text_projection_keeps_legacy_attachment_text_and_skips_metadata() {
    let attachment = |payload| ContentBlock::Extension {
        block_type: agent_model_inference_support::CONTEXT_ATTACHMENT_BLOCK.into(),
        payload,
    };
    let mut input = call(1);
    input.messages = vec![
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![attachment(serde_json::json!({
                "type": "metadata"
            }))]),
        },
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![
                text_block("prompt: ".into()),
                attachment(serde_json::json!({"type": "metadata", "content": "attachment body"})),
            ]),
        },
    ];
    let messages = validate_call(&input, &ModelCapabilities::default(), None, true).unwrap();
    assert!(
        matches!(messages.as_slice(), [KernelMessage::User(text)] if text == "prompt: attachment body")
    );
}

#[tokio::test]
async fn window_and_preparation_do_not_send_then_dispatch_validates_the_actual_input() {
    let (catalog, model, sends) = fixture(vec![Modality::Text]);
    let runtime = runtime(&catalog);
    let window = runtime.model_context_window(None).await.unwrap();
    assert_eq!(window.model, model);
    assert_eq!(window.context_window, 128);
    assert_eq!(window.max_input_tokens, None);
    assert_eq!(window.max_output_tokens, Some(32));
    let prepared = runtime.prepare_call(None, None).await.unwrap();
    assert_eq!(sends.load(Ordering::Relaxed), 0);
    let failure = prepared.complete(call(129)).await.unwrap_err();
    assert_eq!(
        failure.error_code.as_deref(),
        Some("context_window_exceeded")
    );
    assert_eq!(sends.load(Ordering::Relaxed), 0);
    let failure = prepared.complete(call(1)).await.unwrap_err();
    assert_eq!(failure.error_code.as_deref(), Some("INVALID_PREPARED_CALL"));
    let reply = runtime
        .prepare_call(None, None)
        .await
        .unwrap()
        .complete(call(1))
        .await
        .unwrap();
    assert_eq!(reply.content, vec![text_block("answer".into())]);
    assert_eq!(sends.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn window_reports_the_same_declared_limits_for_catalogue_and_bound_turn() {
    let (catalog, model, sends) = configured_fixture(
        ModelCapabilities {
            context_window: Some(128),
            max_input_tokens: Some(96),
            max_output_tokens: Some(48),
            ..Default::default()
        },
        None,
    );
    let runtime = runtime(&catalog);
    let target = ModelTargetOptions {
        route: model.provider_id.clone(),
        model_id: Some(model.model_id.clone()),
    };
    let window = runtime.model_context_window(Some(target)).await.unwrap();
    assert_eq!(window.model, model);
    assert_eq!(window.context_window, 128);
    assert_eq!(window.max_input_tokens, Some(96));
    assert_eq!(window.max_output_tokens, Some(48));

    let provider = catalog.resolve(&model).unwrap();
    let bound = ScopedModelRuntime::for_turn(
        &provider,
        &KernelModelRequest {
            messages: &[],
            remaining_tokens: 10,
            remaining_cost_micros: 0,
        },
        runtime.context,
        CODECS,
        None,
    );
    assert_eq!(bound.model_context_window(None).await.unwrap(), window);
    assert_eq!(sends.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn known_output_overflow_and_unsupported_text_never_send() {
    let (catalog, _, sends) = fixture(vec![Modality::Text]);
    let prepared = runtime(&catalog).prepare_call(None, None).await.unwrap();
    let failure = prepared.complete(call(100)).await.unwrap_err();
    assert_eq!(
        failure.error_code.as_deref(),
        Some("output_limit_exceeds_window")
    );
    assert_eq!(sends.load(Ordering::Relaxed), 0);

    let (catalog, _, sends) = fixture(vec![Modality::Image]);
    let prepared = runtime(&catalog).prepare_call(None, None).await.unwrap();
    let failure = prepared
        .complete(call(1))
        .await
        .unwrap_err()
        .into_kernel_failure();
    assert_eq!(failure.category, ErrorCategory::Validation);
    assert_eq!(sends.load(Ordering::Relaxed), 0);
}

struct SessionSelectorFixture {
    current: Result<ModelRef, ModelSelectionError>,
    initial: Result<ModelRef, ModelSelectionError>,
}

impl ModelSelectionBackend for SessionSelectorFixture {
    fn current(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
    ) -> Result<model_access_contracts::SessionModelChoice, ModelSelectionError> {
        self.current
            .clone()
            .map(|model| model_access_contracts::SessionModelChoice {
                model,
                stored: None,
                revision: None,
            })
    }

    fn initial_model(&self, _: TurnAdmissionScope<'_>) -> Result<ModelRef, ModelSelectionError> {
        self.initial.clone()
    }

    fn initial_model_for(
        &self,
        _: TurnAdmissionScope<'_>,
        _: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        unreachable!()
    }

    fn select_for_session(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
        _: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        unreachable!()
    }

    fn restore_default(
        &self,
        _: &str,
        _: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        unreachable!()
    }

    fn resolve_role(
        &self,
        _: core_contracts::ModelRole,
        _: Option<&str>,
        _: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        unreachable!()
    }

    fn default_preference(
        &self,
        _: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        unreachable!()
    }

    fn set_default(
        &self,
        _: TurnAdmissionScope<'_>,
        _: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        unreachable!()
    }
}

#[tokio::test]
async fn missing_session_uses_only_the_current_requests_agent_model() {
    let model = ModelRef {
        provider_id: Some("test".into()),
        model_id: "org/instance-model".into(),
    };
    let default_model = ModelRef {
        provider_id: Some(model.provider_id.clone().unwrap()),
        model_id: "org/default-model".into(),
    };
    let adapter: Arc<dyn ModelAdapter> = Arc::new(FakeModel {
        sends: Arc::new(AtomicUsize::new(0)),
        capabilities: ModelCapabilities {
            context_window: Some(128),
            ..Default::default()
        },
        profile: None,
    });
    let catalog = crate::model_catalog(
        default_model.clone(),
        vec![ModelProviderInfo {
            id: model.provider_id.clone().unwrap(),
            name: "Test provider".into(),
            models: vec![model.model_id.clone(), default_model.model_id.clone()],
            default_model: default_model.model_id.clone(),
        }],
        BTreeMap::from([
            (model.clone(), adapter.clone()),
            (default_model.clone(), adapter),
        ]),
    );
    let mut context = runtime(&catalog).context;
    context.session_id = Some("active-session".into());
    let selector = SessionSelectorFixture {
        current: Err(ModelSelectionError::SessionNotFound),
        initial: Ok(default_model.clone()),
    };
    let bound =
        ScopedModelRuntime::for_catalog(&catalog, Some(&selector), None, context.clone(), CODECS);

    assert!(matches!(
        bound.prepare_call(None, None).await,
        Err(MODEL_UNAVAILABLE)
    ));
    let prepared = SessionModelFallback::Selected(model.clone())
        .scope(&context, bound.prepare_call(None, None))
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, model);
    let window = SessionModelFallback::Selected(model.clone())
        .scope(&context, bound.model_context_window(None))
        .await
        .unwrap();
    assert_eq!(window.model, model);
    assert_eq!(window.context_window, 128);

    let controls = PrepareCallOptions {
        target: None,
        controls: Some(CallControls::default()),
    };
    let prepared = SessionModelFallback::Selected(model.clone())
        .scope(&context, bound.prepare_call(Some(controls), None))
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, model);
    assert_eq!(
        SessionModelFallback::Initial
            .scope(&context, bound.prepare_call(None, None))
            .await
            .unwrap()
            .model_info
            .model,
        default_model
    );

    let mut unrelated = context.clone();
    unrelated.session_id = Some("another-session".into());
    let result = SessionModelFallback::Selected(model.clone())
        .scope(&unrelated, bound.prepare_call(None, None))
        .await;
    assert!(matches!(result, Err(MODEL_UNAVAILABLE)));

    let explicit = PrepareCallOptions {
        target: Some(ModelTargetOptions {
            route: default_model.provider_id.clone(),
            model_id: Some(default_model.model_id.clone()),
        }),
        controls: None,
    };
    let prepared = SessionModelFallback::Selected(model.clone())
        .scope(&context, bound.prepare_call(Some(explicit), None))
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, default_model);

    for (current, expected) in [
        (Ok(default_model.clone()), Ok(default_model)),
        (
            Err(ModelSelectionError::Unavailable),
            Err(MODEL_UNAVAILABLE),
        ),
        (
            Err(ModelSelectionError::ModelUnavailable),
            Err(MODEL_UNAVAILABLE),
        ),
    ] {
        let selector = SessionSelectorFixture {
            current,
            initial: Ok(model.clone()),
        };
        let bound = ScopedModelRuntime::for_catalog(
            &catalog,
            Some(&selector),
            None,
            context.clone(),
            CODECS,
        );
        let result = SessionModelFallback::Selected(model.clone())
            .scope(&context, bound.prepare_call(None, None))
            .await
            .map(|prepared| prepared.model_info.model);
        assert_eq!(result, expected);
    }
}

#[tokio::test]
async fn initial_session_without_defaults_dispatches_to_available_text_model() {
    let image = ModelRef {
        provider_id: Some("a-image".into()),
        model_id: "image".into(),
    };
    let alternative = ModelRef {
        provider_id: Some("b-text".into()),
        model_id: "a-other".into(),
    };
    let expected = ModelRef {
        provider_id: Some("b-text".into()),
        model_id: "z-preferred".into(),
    };
    let later = ModelRef {
        provider_id: Some("c-text".into()),
        model_id: "text".into(),
    };
    let sends = Arc::new(AtomicUsize::new(0));
    let adapter = |input, output, sends| -> Arc<dyn ModelAdapter> {
        Arc::new(FakeModel {
            sends,
            capabilities: ModelCapabilities {
                input_modalities: Some(input),
                output_modalities: Some(output),
                max_output_tokens: Some(32),
                ..Default::default()
            },
            profile: None,
        })
    };
    let image_adapter = adapter(vec![Modality::Text], vec![Modality::Image], Arc::default());
    let expected_adapter = adapter(vec![Modality::Text], vec![Modality::Text], sends.clone());
    let other_adapter = adapter(vec![Modality::Text], vec![Modality::Text], Arc::default());
    let provider = |default: &ModelRef, models: Vec<String>| ModelProviderInfo {
        id: default.provider_id.clone().unwrap(),
        name: default.provider_id.clone().unwrap(),
        models,
        default_model: default.model_id.clone(),
    };
    let missing_default = ModelRef {
        provider_id: Some("absent".into()),
        model_id: "absent".into(),
    };
    let image_provider = provider(&image, vec![image.model_id.clone()]);
    let catalog = crate::model_catalog(
        missing_default.clone(),
        vec![
            provider(&later, vec![later.model_id.clone()]),
            provider(
                &expected,
                vec![alternative.model_id.clone(), expected.model_id.clone()],
            ),
            image_provider.clone(),
        ],
        BTreeMap::from([
            (image.clone(), image_adapter.clone()),
            (expected.clone(), expected_adapter),
            (alternative, other_adapter.clone()),
            (later, other_adapter),
        ]),
    );
    let mut context = runtime(&catalog).context;
    context.session_id = Some("new-transcript-session".into());
    let selector = SessionSelectorFixture {
        current: Err(ModelSelectionError::SessionNotFound),
        initial: Err(ModelSelectionError::ModelUnavailable),
    };
    let bound =
        ScopedModelRuntime::for_catalog(&catalog, Some(&selector), None, context.clone(), CODECS);
    let prepared = SessionModelFallback::Initial
        .scope(&context, bound.prepare_call(None, None))
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, expected);
    assert!(prepared.complete(call(1)).await.is_ok());
    assert_eq!(sends.load(Ordering::Relaxed), 1);

    let unavailable = SessionSelectorFixture {
        current: Err(ModelSelectionError::SessionNotFound),
        initial: Err(ModelSelectionError::Unavailable),
    };
    let bound = ScopedModelRuntime::for_catalog(
        &catalog,
        Some(&unavailable),
        None,
        context.clone(),
        CODECS,
    );
    assert!(matches!(
        SessionModelFallback::Initial
            .scope(&context, bound.prepare_call(None, None))
            .await,
        Err(MODEL_UNAVAILABLE)
    ));

    let image_only = crate::model_catalog(
        missing_default,
        vec![image_provider],
        BTreeMap::from([(image, image_adapter)]),
    );
    let bound = ScopedModelRuntime::for_catalog(
        &image_only,
        Some(&selector),
        None,
        context.clone(),
        CODECS,
    );
    assert!(matches!(
        SessionModelFallback::Initial
            .scope(&context, bound.prepare_call(None, None))
            .await,
        Err(MODEL_UNAVAILABLE)
    ));
}

#[tokio::test]
async fn only_a_matching_initial_session_call_can_use_the_hosts_fixed_model() {
    let (catalog, model, sends) = fixture(vec![Modality::Text]);
    let mut context = runtime(&catalog).context;
    context.session_id = Some("paired-session".into());
    let bound = ScopedModelRuntime::for_catalog_with_session_models(
        &catalog,
        None,
        None,
        context.clone(),
        CODECS,
        None,
        SessionDefault::FixedCatalog,
    );
    assert!(matches!(
        bound.prepare_call(None, None).await,
        Err(MODEL_UNAVAILABLE)
    ));
    let mut other = context.clone();
    other.session_id = Some("different".into());
    assert!(matches!(
        SessionModelFallback::Initial
            .scope(&other, bound.prepare_call(None, None))
            .await,
        Err(MODEL_UNAVAILABLE)
    ));
    let dynamic = ScopedModelRuntime::for_catalog(&catalog, None, None, context.clone(), CODECS);
    assert!(matches!(
        SessionModelFallback::Initial
            .scope(&context, dynamic.prepare_call(None, None))
            .await,
        Err(MODEL_UNAVAILABLE)
    ));
    let prepared = SessionModelFallback::Initial
        .scope(&context, bound.prepare_call(None, None))
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, model);
    assert!(prepared.complete(call(1)).await.is_ok());
    assert_eq!(sends.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn failed_discovery_distinguishes_missing_selection_from_no_usable_catalog() {
    use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, PluginRunContext, Runtime};
    use model_providers_contracts::events::{
        CatalogEmptyEvent, SessionModelPermissionLostEvent, SessionModelPermissionRestoredEvent,
    };
    use model_providers_contracts::model_defaults::{
        ModelCallDefaultsFuture, ModelCallDefaultsReader,
    };
    struct Failed;
    impl ModelCallDefaultsReader for Failed {
        fn catalog_fetch_failed(&self, _: Option<&ModelRouteScope>) -> bool {
            true
        }
        fn get<'a>(
            &'a self,
            _: &'a ModelRef,
            _: Option<&'a ModelRouteScope>,
            _: &'a core_contracts::ModelAdapterIdentity,
        ) -> ModelCallDefaultsFuture<'a> {
            Box::pin(async { Ok(Default::default()) })
        }
    }
    let bus = Runtime::new(tokio::runtime::Handle::current());
    let host = bus.context();
    let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
    let (tx, mut context) = tokio::sync::mpsc::unbounded_channel();
    let _plugin = host
        .inject(
            "test.discovery-events",
            InjectSpec::none(),
            move |ctx: PluginRunContext| {
                ctx.provide(Arc::new(ModelCallDefaults(Arc::new(Failed))))
                    .unwrap();
                macro_rules! listen {
                    ($event:ty,$name:literal) => {{
                        let send = send.clone();
                        ctx.on(Listener::<$event>::sync(move |_, _| {
                            send.send($name).unwrap();
                            Ok(())
                        })
                        .options(ListenerOptions::global()))
                            .unwrap();
                    }};
                }
                listen!(CatalogEmptyEvent, "empty");
                listen!(SessionModelPermissionLostEvent, "lost");
                listen!(SessionModelPermissionRestoredEvent, "restored");
                tx.send(ctx).unwrap();
                async { Ok::<_, std::io::Error>(()) }
            },
        )
        .await
        .unwrap();
    let notifications =
        crate::model_events::ModelNotifications::new(context.recv().await.unwrap()).unwrap();
    let selected = ModelRef {
        provider_id: Some("test".into()),
        model_id: "selected".into(),
    };
    let empty = crate::model_catalog(selected.clone(), vec![], BTreeMap::new());
    let cached = |id: &str| {
        let model = ModelRef {
            model_id: id.into(),
            ..selected.clone()
        };
        let adapter: Arc<dyn ModelAdapter> = Arc::new(FakeModel {
            sends: Arc::new(AtomicUsize::new(0)),
            capabilities: ModelCapabilities::default(),
            profile: None,
        });
        crate::model_catalog(
            model.clone(),
            vec![ModelProviderInfo {
                id: "test".into(),
                name: "test".into(),
                models: vec![id.into()],
                default_model: id.into(),
            }],
            BTreeMap::from([(model, adapter)]),
        )
    };
    let other = cached("another");
    let restored = cached("selected");
    let mut call = runtime(&empty).context;
    call.session_id = Some("discovery".into());
    for (catalog, usable, expected) in [
        (&empty, false, Some("empty")),
        (&empty, false, None),
        (&other, false, Some("lost")),
        (&empty, false, Some("empty")),
        (&restored, true, Some("restored")),
        (&restored, true, None),
        (&empty, false, Some("empty")),
    ] {
        let scoped = ScopedModelRuntime::for_catalog(catalog, None, None, call.clone(), CODECS)
            .with_call_defaults(Some(host.get::<ModelCallDefaults>().unwrap()))
            .with_events(notifications.clone());
        let options = PrepareCallOptions {
            target: Some(ModelTargetOptions {
                route: selected.provider_id.clone(),
                model_id: Some(selected.model_id.clone()),
            }),
            controls: None,
        };
        let result = SessionModelFallback::Selected(selected.clone())
            .scope(&call, scoped.prepare_call(Some(options), None))
            .await;
        assert_eq!(result.is_ok(), usable);
        assert_eq!(events.try_recv().ok(), expected);
        assert!(events.try_recv().is_err());
    }
}
