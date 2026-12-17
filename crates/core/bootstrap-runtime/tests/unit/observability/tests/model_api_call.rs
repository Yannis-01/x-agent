use super::Captured;
use crate::observability;
use codeagent_plugin_cac_llm::{CodecRegistry, ScopedModelRuntime, model_catalog};
use core_contracts::{
    CallContext, KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction, ModelAdapter,
    ModelChunk, ModelChunkStream, ModelProviderInfo, ModelRef, ModelReply, ModelStreamHeader,
    ModelUsage, RequestId, SessionId, SubjectId, TraceId, TurnId,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallPurpose, Chunk, LlmRuntimeApi, ModelTargetOptions,
    PrepareCallOptions, Role,
};
use std::{collections::BTreeMap, fs, sync::Arc, time::Instant};
use tracing::instrument::WithSubscriber;

struct ModelFixture;

impl ModelAdapter for ModelFixture {
    fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
        Box::pin(stream::iter([
            ModelChunk::Start(ModelStreamHeader {
                message_id: None,
                model_id: Some("served-model".into()),
            }),
            ModelChunk::TextDelta {
                block_index: 0,
                text: "fixture response".into(),
            },
            ModelChunk::Finish(Ok(ModelReply {
                action: ModelAction::Final("fixture response".into()),
                usage: ModelUsage {
                    input_tokens: 27,
                    output_tokens: 9,
                    cached_input_tokens: 12,
                    ..Default::default()
                },
            })),
        ]))
    }
}

#[tokio::test]
async fn model_calls_write_json_lines_only_to_the_model_management_file() {
    let logs = tempfile::tempdir().unwrap();
    let local = Captured::default();
    let runtime = Captured::default();
    let context = Captured::default();
    let (model_writer, guard) =
        observability::buffered_log_writer(logs.path(), "model-management.log");
    let subscriber = observability::subscriber(
        None,
        {
            let local = local.clone();
            move || local.clone()
        },
        {
            let runtime = runtime.clone();
            move || runtime.clone()
        },
        {
            let context = context.clone();
            move || context.clone()
        },
        model_writer,
        std::io::sink,
        std::io::sink,
    );

    async {
        tracing::debug!(target: crate::observability::AGENT_RUNTIME_LOG_TARGET, "runtime fixture");
        tracing::debug!(target: "codeagent_context_fixture", "context fixture");

        let model = ModelRef {
            provider_id: Some("fixture-provider".into()),
            model_id: "configured-model".into(),
        };
        let catalog = model_catalog(
            model.clone(),
            vec![ModelProviderInfo {
                id: "fixture-provider".into(),
                name: "Fixture".into(),
                models: vec![model.model_id.clone()],
                default_model: model.model_id.clone(),
            }],
            BTreeMap::from([(
                model.clone(),
                Arc::new(ModelFixture) as Arc<dyn ModelAdapter>,
            )]),
        );
        let mut context = CallContext::new(
            RequestId::new("request"),
            TraceId::new("trace"),
            Instant::now() + std::time::Duration::from_secs(5),
            SubjectId::from("owner"),
        );
        context.session_id = Some(SessionId::from("session"));
        context.turn_id = Some(TurnId::from("turn"));

        let inference = ScopedModelRuntime::for_catalog(
            &catalog,
            None,
            None,
            context.clone(),
            CodecRegistry::https_builtins(),
        );
        for (purpose, cancel) in [
            (CallPurpose::Primary, false),
            (CallPurpose::Compaction, true),
        ] {
            let prepared = inference
                .prepare_call(
                    Some(PrepareCallOptions {
                        target: Some(ModelTargetOptions {
                            route: None,
                            model_id: Some(model.model_id.clone()),
                        }),
                        controls: None,
                    }),
                    None,
                )
                .await
                .unwrap();
            let signal = core_contracts::CancellationToken::new();
            let mut chunks = prepared.stream(AdapterCall {
                messages: vec![AdapterMessage {
                    role: Role::User,
                    content: model_access_contracts::inference::MessageContent::Text(
                        "fixture prompt".into(),
                    ),
                }],
                system: Vec::new(),
                tools: Vec::new(),
                metadata: Default::default(),
                purpose,
                budget: None,
                task_budget: None,
                signal: signal.clone(),
            });
            core_runtime_services::llm::with_model_call_subagent(
                cancel.then(|| "child-agent".into()),
                async {
                    assert!(matches!(chunks.next().await, Some(Chunk::Start(_))));
                    if cancel {
                        signal.cancel();
                        drop(chunks);
                    } else {
                        while let Some(chunk) = chunks.next().await {
                            if let Chunk::Finish(result) = chunk {
                                assert_eq!(result.unwrap().usage.output_tokens, 9);
                                break;
                            }
                        }
                    }
                },
            )
            .await;
        }

        context.plugin_id = Some(core_contracts::PluginId::from("session-meta-title"));
        let provider = catalog.resolve(&model).unwrap();
        let reply = provider
            .complete(
                KernelModelRequest {
                    messages: &[KernelMessage::User("fixture prompt".into())],
                    remaining_tokens: 32,
                    remaining_cost_micros: 0,
                },
                context,
            )
            .await
            .unwrap();
        assert_eq!(reply.usage.output_tokens, 9);
    }
    .with_subscriber(subscriber)
    .await;
    drop(guard);

    assert!(local.lines().is_empty());
    assert_eq!(runtime.lines().len(), 1);
    assert_eq!(context.lines().len(), 1);
    let mut files = fs::read_dir(logs.path()).unwrap();
    let file = files.next().unwrap().unwrap();
    assert!(files.next().is_none());
    assert!(
        file.file_name()
            .to_string_lossy()
            .starts_with("model-management.log.")
    );
    let raw = fs::read_to_string(file.path()).unwrap();
    assert!(!raw.contains("fixture prompt"));
    assert!(!raw.contains("fixture response"));
    let lines: Vec<serde_json::Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert_eq!(line["target"], "agent");
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["pid"], std::process::id());
        assert!(line["timestamp"].as_str().unwrap().ends_with('Z'));
        let fields = &line["fields"];
        assert_eq!(fields["message"], "model_api_call");
        assert_eq!(fields["model"], "configured-model");
        assert_eq!(fields["provider_id"], "fixture-provider");
        assert_eq!(fields["response_model_id"], "served-model");
        assert_eq!(fields["session_id"], "session");
        assert_eq!(fields["turn_id"], "turn");
        assert!(fields["duration"].is_u64());
        assert!(fields["enable_thinking"].is_null());
        assert!(fields.get("tier").is_none());
    }
    assert_eq!(lines[0]["fields"]["source"], "sdk");
    let ttft = lines[0]["fields"]["ttft"].as_u64().unwrap();
    assert!(ttft <= lines[0]["fields"]["duration"].as_u64().unwrap());
    assert_eq!(lines[0]["fields"]["stopReason"], "stop");
    assert!(lines[0]["fields"].get("agentId").is_none());
    assert_eq!(lines[1]["fields"]["source"], "compact");
    assert_eq!(lines[1]["fields"]["agentId"], "child-agent");
    assert_eq!(lines[1]["fields"]["outcome"], "cancelled");
    assert!(lines[1]["fields"]["ttft"].is_null());
    assert!(lines[1]["fields"]["tokens"]["in"].is_null());
    assert_eq!(lines[2]["fields"]["source"], "title");
    assert_eq!(lines[2]["fields"]["caller_plugin_id"], "session-meta-title");
    assert!(lines[2]["fields"].get("agentId").is_none());
    for index in [0, 2] {
        let fields = &lines[index]["fields"];
        assert_eq!(fields["outcome"], "success");
        assert_eq!(fields["tokens"]["in"], 27);
        assert_eq!(fields["tokens"]["out"], 9);
        assert_eq!(fields["tokens"]["cache_read"], 12);
        assert!(fields["tokens"]["cache_create"].is_null());
    }
}
