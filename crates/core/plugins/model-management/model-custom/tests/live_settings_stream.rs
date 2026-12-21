use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway, LlmRuntimePlugin};
use codeagent_plugin_model_custom::{
    CustomModelPlugin, CustomModelPluginConfig, CustomSettings, ProviderRegistration,
};
use codeagent_plugin_storage::{
    LocalFileBackend, LocalJsonlBackend, LocalSqliteBackend, StorageConfig,
};
use cordis_plugin_sdk::{Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{
    CallContext, CustomModelGateway, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelContentBlock, ModelListFuture,
    ModelRef, ModelReply, ModelStreamHeader, ModelUsage, TextProviderIdentity,
};
use core_runtime_services::llm::LlmRuntimeService;
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallControls, CallPurpose, CancellationToken, Chunk, ContentBlock,
    ContentBlockType, MessageContent, PrepareCallOptions, Role, StopReason,
};
use model_providers_contracts::model_defaults::{
    ModelDefaults, RequestOverrides, SettingsModelGateway,
};
use std::{
    env, fs, io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use storage_contracts::{
    services::StorageService,
    storage::{DbFilter, DbRecord, DbValue},
};
use tokio::runtime::Handle;
use zeroize::Zeroizing;

const FIXTURE_MODEL: &str = "org/fixture";
const FIXTURE_USAGE: ModelUsage = ModelUsage {
    input_tokens: 5,
    output_tokens: 2,
    cached_input_tokens: 1,
    cost_micros: 3,
};
const PROMPT: &str = "Reply with only the word Hello.";

#[tokio::test]
async fn settings_model_streams_through_published_service() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        br#"{"enterprise":{"providers":{"fixture":{
            "protocol":"openai-chat","apiBaseUrl":"https://fixture.invalid/v1",
            "apiKey":"fixture-key","mainModel":"org/fixture"
        }}}}"#,
    )
    .unwrap();
    let settings = CustomSettings::parse(Some(&fs::read(path).unwrap()), None).unwrap();
    let (model, registrations) = settings
        .prepare_models_with_request_options(
            |protocol, url, key, _| {
                assert_eq!(protocol.profile(), "openai-chat");
                assert_eq!(url, "https://fixture.invalid/v1");
                assert_eq!(key, "fixture-key");
                Ok(Arc::new(FixtureAdapter::default()))
            },
            |_| panic!("the fixture uses a plaintext credential"),
            false,
            false,
            |profile| profile == "openai-chat",
        )
        .unwrap()
        .unwrap();
    assert_eq!(model.provider_id.as_deref(), Some("fixture"));
    assert_eq!(model.model_id, FIXTURE_MODEL);

    let chunks = stream_registered_model(model, registrations).await;
    let [
        Chunk::Start(header),
        Chunk::BlockStart {
            block_index: 0,
            r#type: ContentBlockType::Text,
        },
        Chunk::TextDelta {
            block_index: 0,
            text: first,
        },
        Chunk::TextDelta {
            block_index: 0,
            text: second,
        },
        Chunk::BlockCompleted {
            block_index: 0,
            block,
        },
        Chunk::Usage(usage),
        Chunk::Finish(Ok(reply)),
    ] = chunks.as_slice()
    else {
        panic!("unexpected chunks: {chunks:?}");
    };
    assert_eq!(header.model_request_id.as_deref(), Some("fixture-request"));
    assert!(header.message_id.is_some());
    assert_eq!(header.message_id, reply.message_id);
    assert_eq!(header.resolved_model_id, FIXTURE_MODEL);
    assert_eq!((first.as_str(), second.as_str()), ("Hel", "lo"));
    assert!(matches!(block, ContentBlock::Text { text, .. } if text == "Hello"));
    assert_eq!(*usage, FIXTURE_USAGE);
    assert_eq!(reply.usage, FIXTURE_USAGE);
    assert_eq!(reply.finish, StopReason::EndTurn);
    assert_eq!(reply.content.as_slice(), std::slice::from_ref(block));
}

#[tokio::test]
async fn sqlite_call_defaults_are_frozen_at_prepare_and_yield_to_explicit_values() {
    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("model-catalog.sqlite");
    let config = StorageConfig::default();
    let storage = Arc::new(StorageService::new(
        Arc::new(LocalSqliteBackend::new(config.clone()).unwrap()),
        Arc::new(LocalJsonlBackend::new(config.clone()).unwrap()),
        Arc::new(LocalFileBackend::new(config).unwrap()),
    ));
    let adapter = FixtureAdapter::default();
    let settings = CustomSettings::parse(
        Some(br#"{"enterprise":{"providers":{"fixture":{
            "apiBaseUrl":"https://fixture.invalid/v1","apiKey":"fixture-key","mainModel":"org/fixture",
            "temperature":0.3,"topP":0.9,
            "modelCapabilities":{"org/fixture":{"maxOutputTokens":512}},
            "modelDefaults":{"org/fixture":{"temperature":0.4,"max_output_tokens":256,"callControls":{
                "thinking":{"enabled":{"budgetTokens":128}},"effortValue":"high",
                "enablePromptCaching":true,"skipCacheWrite":true,
                "toolChoice":{"auto":{"disableParallelToolUse":true}},
                "outputFormat":{"type":"json_object"},"speed":"fast","transport":"nonStream"
            }}}
        }}}}"#),
        None,
    ).unwrap();
    let (model, registrations) = settings
        .prepare_models_with_request_options(
            |_, _, _, _| Ok(Arc::new(adapter.clone())),
            |_| unreachable!("fixture uses a plaintext credential"),
            false,
            true,
            |profile| profile == "openai-chat",
        )
        .unwrap()
        .unwrap();
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let catalog = codeagent_plugin_cac_llm::Factory
        .activate(&context, model.clone())
        .await
        .unwrap();
    let custom = context
        .plugin(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(registrations)
                .with_catalog_storage(storage.clone(), database_path.clone()),
        )
        .await
        .unwrap();
    let inference = context.plugin(LlmRuntimePlugin, ()).await.unwrap();
    let storage_handle = storage.open_database(database_path).await.unwrap();
    let llm = context.get::<LlmRuntimeService>().unwrap();
    llm.call_async(|service, _| async move {
        let scope = service
            .bind(
                CallContext::new(
                    "output-test".into(),
                    "output-test".into(),
                    Instant::now() + Duration::from_secs(10),
                    "output-test".into(),
                ),
                None,
            )
            .unwrap();
        let table = "custom_provider_models_cache";
        let rows = storage_handle
            .db_query(table.into(), DbFilter::default())
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        let filter = DbFilter {
            eq: ["cache_key", "scope_key"]
                .into_iter()
                .map(|column| (column.into(), row[column].clone()))
                .collect(),
            ..DbFilter::default()
        };
        let DbValue::Text(payload) = &row["payload_json"] else {
            panic!("model catalog payload must be JSON text");
        };
        let mut payload: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(
            payload["providerId"],
            model.provider_id.as_deref().unwrap_or_default()
        );
        let cached = &payload["models"][0];
        assert_eq!(cached["modelId"], model.model_id.as_str());
        assert_eq!(cached["output"], 512);
        assert_eq!(cached["modelParam"]["max_output_tokens"], 256);
        assert_eq!(cached["modelParam"]["temperature"], 0.4);
        assert_eq!(cached["modelParam"]["top_p"], 0.9);
        assert_eq!(
            cached["modelParam"]["callControls"]["enablePromptCaching"],
            true
        );

        let mut legacy = payload.clone();
        legacy.as_object_mut().unwrap().remove("providerId");
        legacy["models"][0]
            .as_object_mut()
            .unwrap()
            .remove("configDigest");
        assert_eq!(
            storage_handle
                .db_update(
                    table.into(),
                    filter.clone(),
                    DbRecord::from([("payload_json".into(), DbValue::Text(legacy.to_string()))]),
                )
                .await
                .unwrap(),
            1
        );
        let prepared = scope.prepare_call(None, None).await.unwrap();
        assert_eq!(prepared.model_info.model, model);
        let refreshed = storage_handle
            .db_query(table.into(), filter.clone())
            .await
            .unwrap();
        let DbValue::Text(refreshed) = &refreshed[0]["payload_json"] else {
            panic!("model catalog payload must be JSON text");
        };
        let current: serde_json::Value = serde_json::from_str(refreshed).unwrap();
        assert_eq!(current, payload);

        payload["models"][0]["modelParam"]["max_output_tokens"] = 384.into();
        payload["models"][0]["modelParam"]["temperature"] = 0.7.into();
        payload["models"][0]["modelParam"]["top_p"] = 0.8.into();
        payload["models"][0]["modelParam"]["stop"] = serde_json::json!(["end"]);
        payload["models"][0]["modelParam"]["callControls"]["effortValue"] = "max".into();
        assert_eq!(
            storage_handle
                .db_update(
                    table.into(),
                    filter,
                    DbRecord::from([("payload_json".into(), DbValue::Text(payload.to_string()))]),
                )
                .await
                .unwrap(),
            1
        );
        prepared.complete(fixture_call()).await.unwrap();
        scope
            .prepare_call(None, None)
            .await
            .unwrap()
            .complete(fixture_call())
            .await
            .unwrap();
        let mut output_limit = CallControls::default();
        output_limit.max_output_tokens_override = Some(128);
        scope
            .prepare_call(
                Some(PrepareCallOptions {
                    target: None,
                    controls: Some(output_limit),
                }),
                None,
            )
            .await
            .unwrap()
            .complete(fixture_call())
            .await
            .unwrap();
        let mut controls = CallControls::default();
        controls.max_output_tokens_override = Some(64);
        controls.enable_prompt_caching = Some(false);
        controls.skip_cache_write = Some(false);
        controls.transport = Some(model_access_contracts::inference::TransportPreference::Auto);
        controls.tool_choice = Some(model_access_contracts::inference::ToolChoice::None);
        controls.output_format = Some(model_access_contracts::inference::JsonFormat(
            serde_json::json!({"type":"text"}),
        ));
        controls.temperature = Some(0.0);
        controls.top_p = Some(0.5);
        controls.stop = Some(vec!["done".into()]);
        controls.effort_value = Some(model_access_contracts::inference::EffortValue("low".into()));
        scope
            .prepare_call(
                Some(PrepareCallOptions {
                    target: None,
                    controls: Some(controls),
                }),
                None,
            )
            .await
            .unwrap()
            .complete(fixture_call())
            .await
            .unwrap();
        storage_handle.close().await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(*adapter.limits.lock().unwrap(), [256, 384, 128, 64]);
    let sent = adapter.overrides.lock().unwrap().clone();
    let mut expected: CallControls = serde_json::from_value(serde_json::json!({
        "thinking": { "enabled": { "budgetTokens": 128 } },
        "effortValue": "high",
        "enablePromptCaching": true,
        "skipCacheWrite": true,
        "toolChoice": { "auto": { "disableParallelToolUse": true } },
        "outputFormat": { "type": "json_object" },
        "speed": "fast",
        "transport": "nonStream"
    }))
    .unwrap();
    expected.temperature = Some(0.4);
    expected.top_p = Some(0.9);
    expected.max_output_tokens_override = Some(256);
    assert_eq!(sent[0].controls, expected);
    assert_eq!((sent[0].temperature, sent[0].top_p), (Some(0.4), Some(0.9)));
    expected.effort_value = Some(model_access_contracts::inference::EffortValue("max".into()));
    expected.temperature = Some(0.7);
    expected.top_p = Some(0.8);
    expected.stop = Some(vec!["end".into()]);
    expected.max_output_tokens_override = Some(384);
    assert_eq!(sent[1].controls, expected);
    assert_eq!((sent[1].temperature, sent[1].top_p), (Some(0.7), Some(0.8)));
    expected.max_output_tokens_override = Some(128);
    assert_eq!(sent[2].controls, expected);
    expected.tool_choice = Some(model_access_contracts::inference::ToolChoice::None);
    expected.output_format = Some(model_access_contracts::inference::JsonFormat(
        serde_json::json!({"type":"text"}),
    ));
    expected.temperature = Some(0.0);
    expected.top_p = Some(0.5);
    expected.stop = Some(vec!["done".into()]);
    expected.effort_value = Some(model_access_contracts::inference::EffortValue("low".into()));
    expected.max_output_tokens_override = Some(64);
    expected.enable_prompt_caching = Some(false);
    expected.skip_cache_write = Some(false);
    expected.transport = Some(model_access_contracts::inference::TransportPreference::Auto);
    assert_eq!(sent[3].controls, expected);
    assert_eq!((sent[3].temperature, sent[3].top_p), (Some(0.0), Some(0.5)));
    assert_eq!(sent[3].reasoning_effort.as_deref(), Some("low"));
    assert!(
        inference
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(custom.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(catalog.dispose().await.unwrap().cleanup_failures.is_empty());
}

#[tokio::test]
#[ignore = "sends a real model request using the explicitly supplied settings file"]
async fn live_settings_bind_and_dispatch_model() {
    codeagent_plugin_environment_management::ensure_test_environment();
    let path = env::var_os("CODEAGENT_TEST_MODEL_SETTINGS")
        .expect("set CODEAGENT_TEST_MODEL_SETTINGS to the settings file to probe");
    let bytes = Zeroizing::new(fs::read(path).expect("could not read model settings"));
    let mut settings = CustomSettings::parse(Some(bytes.as_slice()), None)
        .expect("could not decode model settings");
    if let Ok(requested) = env::var("CODEAGENT_TEST_MODEL_PROVIDER") {
        settings.providers.retain(|id, _| id == &requested);
    }
    let (model, registrations) = settings
        .prepare_models_with_request_options(
            |protocol, url, key, options| {
                let gateway = HttpsModelGateway::from_settings(
                    url,
                    key,
                    protocol.profile(),
                    options.headers,
                    options.temperature,
                    options.top_p,
                )?;
                Ok(Arc::new(gateway))
            },
            |_| {
                Err(std::io::Error::other(
                    "live test requires an explicit plaintext fixture credential",
                ))
            },
            true,
            false,
            |profile| HttpsCodecRegistry::builtins().contains(profile),
        )
        .unwrap_or_else(|_| panic!("could not prepare HTTPS model registrations"))
        .expect("no eligible Settings provider");

    let chunks = stream_registered_model(model, registrations).await;
    let (finish, progress) = chunks.split_last().expect("model stream is empty");
    let Chunk::Finish(result) = finish else {
        panic!("model stream ended without a terminal chunk");
    };
    let reply = result.as_ref().unwrap_or_else(|failure| {
        panic!("model stream failed: {}", failure.to_public_error().code)
    });
    assert!(
        progress
            .iter()
            .any(|chunk| matches!(chunk, Chunk::TextDelta { text, .. } if !text.trim().is_empty()))
    );
    assert!(
        reply.content.iter().any(
            |block| matches!(block, ContentBlock::Text { text, .. } if !text.trim().is_empty())
        )
    );
    assert!(reply.usage.output_tokens > 0);
    assert!(
        progress
            .iter()
            .any(|chunk| matches!(chunk, Chunk::Usage(usage) if *usage == reply.usage))
    );
}

async fn stream_registered_model(
    model: ModelRef,
    registrations: Vec<ProviderRegistration>,
) -> Vec<Chunk> {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let owner = codeagent_plugin_cac_llm::Factory
        .activate(&context, model.clone())
        .await
        .unwrap();
    let custom = context
        .plugin(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(registrations),
        )
        .await
        .expect("could not mount custom model plugin");
    let service = context.plugin(LlmRuntimePlugin, ()).await.unwrap();
    let published = context
        .reflect()
        .get::<LlmRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .expect("LlmRuntimeService was not published");
    let llm = published
        .bind(
            CallContext::new(
                "settings-test".into(),
                "settings-test".into(),
                Instant::now() + Duration::from_secs(30),
                "settings-test".into(),
            ),
            None,
        )
        .expect("could not bind LlmRuntimeService");
    let mut controls = CallControls::default();
    controls.max_output_tokens_override = Some(256);
    let options = PrepareCallOptions {
        target: None,
        controls: Some(controls),
    };
    let prepared = llm.prepare_call(Some(options), None).await.unwrap();
    assert_eq!(prepared.model_info.model, model);
    let chunks = prepared.stream(fixture_call()).collect().await;
    drop(llm);
    assert!(service.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(custom.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    chunks
}

fn fixture_call() -> AdapterCall {
    AdapterCall {
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(PROMPT.into()),
        }],
        system: Vec::new(),
        tools: Vec::new(),
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    }
}

#[derive(Clone, Default)]
struct FixtureAdapter {
    limits: Arc<Mutex<Vec<u64>>>,
    overrides: Arc<Mutex<Vec<RequestOverrides>>>,
}

impl SettingsModelGateway for FixtureAdapter {
    fn model_with_defaults(
        &self,
        id: &str,
        defaults: ModelDefaults,
        output_limit: Option<u32>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        defaults.validate(output_limit)?;
        self.model_adapter(id)
    }
}

impl CustomModelGateway for FixtureAdapter {
    fn list_models(&self) -> ModelListFuture<'_> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn model_adapter(&self, id: &str) -> io::Result<Arc<dyn ModelAdapter>> {
        assert_eq!(id, FIXTURE_MODEL);
        Ok(Arc::new(self.clone()))
    }
}

impl ModelAdapter for FixtureAdapter {
    fn model_capabilities(&self) -> core_contracts::ModelCapabilities {
        let mut capabilities = core_contracts::ModelCapabilities::default();
        capabilities.protocol.tool_choice = true;
        capabilities.protocol.parallel_tool_calls = true;
        capabilities.protocol.structured_outputs = true;
        capabilities
    }

    fn supports_stop_sequences(&self) -> bool {
        true
    }

    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            approval: Some(TextProviderIdentity {
                plugin_id: "fixture.provider".into(),
                plugin_version: "1".into(),
                config_digest: [0; 32],
            }),
            ..Default::default()
        }
    }

    fn protocol_profile(&self) -> Option<&str> {
        Some("openai-chat")
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        _: CallContext,
    ) -> ModelChunkStream<'a> {
        assert!(matches!(request.messages, [KernelMessage::User(text)] if text == PROMPT));
        self.limits.lock().unwrap().push(request.remaining_tokens);
        self.overrides
            .lock()
            .unwrap()
            .push(RequestOverrides::current());
        Box::pin(futures_util::stream::iter([
            ModelChunk::Start(ModelStreamHeader {
                message_id: Some("fixture-request".into()),
                model_id: Some(FIXTURE_MODEL.into()),
            }),
            ModelChunk::TextDelta {
                block_index: 0,
                text: "Hel".into(),
            },
            ModelChunk::TextDelta {
                block_index: 0,
                text: "lo".into(),
            },
            ModelChunk::BlockCompleted {
                block_index: 0,
                block: ModelContentBlock::Text {
                    text: "Hello".into(),
                },
                validated_usage: Some(FIXTURE_USAGE),
            },
            ModelChunk::Finish(Ok(ModelReply {
                action: ModelAction::Final("Hello".into()),
                usage: FIXTURE_USAGE,
            })),
        ]))
    }
}
