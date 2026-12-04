use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
use codeagent_plugin_model_custom::{CustomModelPlugin, CustomModelPluginConfig, CustomSettings};
use cordis_plugin_sdk::Runtime;
use core_contracts::{CallContext, KernelMessage, KernelModelRequest, ModelAction, ModelChunk};
use futures_util::StreamExt;
use model_access_contracts::services::LlmRuntime;
use std::{
    env, fs,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::runtime::Handle;
use zeroize::Zeroizing;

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
    let models = context.get::<LlmRuntime>().unwrap();
    let mut prepared = models
        .call(|runtime, _| runtime.bind_model(&model))
        .expect("could not access LlmRuntime")
        .expect("could not prepare model call");
    let messages = [KernelMessage::User(
        "Reply with only the word Hello.".into(),
    )];
    let mut stream = prepared
        .dispatch_chunks(
            KernelModelRequest {
                messages: &messages,
                remaining_tokens: 256,
                remaining_cost_micros: 100_000,
            },
            CallContext::new(
                "live-settings-test".into(),
                "live-settings-test".into(),
                Instant::now() + Duration::from_secs(30),
                "live-settings-test".into(),
            ),
        )
        .expect("could not start model stream");
    let mut saw_text = false;
    let mut saw_finish = false;
    while let Some(chunk) = stream.next().await {
        assert!(!saw_finish, "received a chunk after the final result");
        match chunk {
            ModelChunk::TextDelta { text, .. } => saw_text |= !text.trim().is_empty(),
            ModelChunk::Finish(result) => {
                let reply = result.unwrap_or_else(|failure| {
                    panic!("model stream failed: {}", failure.category.code())
                });
                assert!(
                    matches!(reply.action, ModelAction::Final(text) if !text.trim().is_empty())
                );
                assert!(reply.usage.output_tokens > 0);
                saw_finish = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_text && saw_finish,
        "stream must emit text and finish successfully"
    );
    drop(stream);
    drop(prepared);
    assert!(custom.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
}
