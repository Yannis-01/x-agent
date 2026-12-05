use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway, LlmRuntimePlugin};
use codeagent_plugin_model_custom::{
    CustomModelPlugin, CustomModelPluginConfig, CustomSettings, ProviderRegistration,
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
    MessageContent, PrepareCallOptions, Role, StopReason,
};
use model_providers_contracts::model_defaults::SettingsModelGateway;
use std::{
    env, fs, io,
    sync::Arc,
    time::{Duration, Instant},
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
        .prepare_chat(|url, key| {
            assert_eq!(url, "https://fixture.invalid/v1");
            assert_eq!(key, "fixture-key");
            Ok(Arc::new(FixtureAdapter))
        })
        .unwrap()
        .unwrap();
    assert_eq!(model.provider_id, "fixture");
    assert_eq!(model.model_id, FIXTURE_MODEL);

    let chunks = stream_registered_model(model, registrations).await;
    let [
        Chunk::BlockStart(header),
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
#[ignore = "sends a real model request using the explicitly supplied settings file"]
async fn live_settings_bind_and_dispatch_model() {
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
                let empty_headers = Default::default();
                let gateway = HttpsModelGateway::with_profile(
                    url,
                    key,
                    protocol.profile(),
                    HttpsCodecRegistry::builtins(),
                )?
                .with_request_options(
                    options.headers.unwrap_or(&empty_headers),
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
    let prepared = llm
        .prepare_call(
            Some(PrepareCallOptions {
                target: None,
                controls: Some(controls),
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, model);
    let chunks = prepared
        .stream(AdapterCall {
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
        })
        .collect()
        .await;
    drop(llm);
    assert!(service.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(custom.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    chunks
}

struct FixtureAdapter;

impl SettingsModelGateway for FixtureAdapter {}

impl CustomModelGateway for FixtureAdapter {
    fn list_models(&self) -> ModelListFuture<'_> {
        panic!("settings supply the fixture model")
    }

    fn model_adapter(&self, id: &str) -> io::Result<Arc<dyn ModelAdapter>> {
        assert_eq!(id, FIXTURE_MODEL);
        Ok(Arc::new(Self))
    }
}

impl ModelAdapter for FixtureAdapter {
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
        Box::pin(futures_util::stream::iter([
            ModelChunk::BlockStart(ModelStreamHeader {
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
