use codeagent_plugin_cac_llm::{
    CodecRegistry, HttpsCodecRegistry, HttpsModelGateway, ScopedModelRuntime,
};
use codeagent_plugin_model_custom::{CustomModelPlugin, CustomModelPluginConfig, CustomSettings};
use cordis_plugin_sdk::{Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{CallContext, KernelModelRequest};
use model_access_contracts::{
    inference::{CoreError, LlmRuntimeApi, ModelContextWindow},
    services::LlmRuntime,
};
use serde_json::Value;
use std::{
    env, fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::runtime::Handle;
use zeroize::Zeroizing;

async fn check_window(settings_path: &Path, provider: Option<&str>) -> Option<ModelContextWindow> {
    let bytes = Zeroizing::new(fs::read(settings_path).expect("could not read Settings file"));
    let mut settings =
        CustomSettings::parse(Some(&bytes), None).expect("could not decode Settings file");
    if let Some(provider) = provider {
        settings.providers.retain(|id, _| id == provider);
        settings.legacy_providers.clear();
    }
    let (model, registrations) = settings
        .prepare_models_with_request_options(
            |protocol, url, credential, options| {
                let empty_headers = Default::default();
                let gateway = HttpsModelGateway::with_profile(
                    url,
                    credential,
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
                    "window fixture requires a plaintext or environment credential",
                ))
            },
            true,
            false,
            |profile| HttpsCodecRegistry::builtins().contains(profile),
        )
        .expect("could not prepare Settings providers")
        .expect("no eligible Settings provider");

    let declaration: Value =
        serde_json::from_slice(&bytes).expect("could not read declared limits");
    let enterprise = &declaration["enterprise"];
    let local = &enterprise["providers"][model.provider_id.as_str()]["modelCapabilities"]
        [model.model_id.as_str()];
    let common = &enterprise["modelCapabilities"][model.model_id.as_str()];
    let limit = |field: &str| {
        local[field]
            .as_u64()
            .or_else(|| common[field].as_u64())
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
    };
    let expected = limit("contextWindow").map(|context_window| ModelContextWindow {
        model: model.clone(),
        context_window,
        max_input_tokens: limit("maxInputTokens"),
        max_output_tokens: limit("maxOutputTokens"),
    });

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
    let catalog = context
        .reflect()
        .get::<LlmRuntime>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let make_context = || {
        CallContext::new(
            "settings-window".into(),
            "settings-window".into(),
            Instant::now() + Duration::from_secs(5),
            "settings-window".into(),
        )
    };
    let codecs = CodecRegistry {
        contains: |profile| HttpsCodecRegistry::builtins().contains(profile),
        register: |profile, codec| HttpsCodecRegistry::builtins().register_native(profile, codec),
    };
    let scoped = ScopedModelRuntime::for_catalog(&catalog, None, None, make_context(), codecs);
    let provider = catalog
        .resolve(&model)
        .expect("selected provider should be registered");
    let bound = ScopedModelRuntime::for_turn(
        &provider,
        &KernelModelRequest {
            messages: &[],
            remaining_tokens: 256,
            remaining_cost_micros: 100_000,
        },
        make_context(),
        codecs,
        None,
    );
    for result in [
        scoped.model_context_window(None).await,
        bound.model_context_window(None).await,
    ] {
        if let Some(expected) = &expected {
            assert_eq!(
                &result.expect("could not query configured limits"),
                expected
            );
        } else {
            assert!(matches!(
                result,
                Err(CoreError::Unavailable {
                    code: "MODEL_UNAVAILABLE"
                })
            ));
        }
    }
    assert!(custom.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    expected
}

#[tokio::test]
async fn settings_file_window_is_visible_on_catalog_and_bound_turn() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    fs::write(
        &path,
        br#"{"enterprise":{
          "providers":{"fixture":{"apiBaseUrl":"https://fixture.invalid/v1","apiKey":"fixture",
            "mainModel":"org/test","modelCapabilities":{
              "org/test":{"contextWindow":128000,"maxOutputTokens":8192}
            }}}
        }}"#,
    )
    .unwrap();
    let window = check_window(&path, None).await.unwrap();
    assert_eq!(window.context_window, 128_000);
    assert_eq!(window.max_input_tokens, None);
    assert_eq!(window.max_output_tokens, Some(8192));
}

#[tokio::test]
#[ignore = "reads the explicitly supplied Settings file without sending a model request"]
async fn live_settings_read_configured_window() {
    let path = env::var_os("CODEAGENT_TEST_MODEL_SETTINGS")
        .expect("set CODEAGENT_TEST_MODEL_SETTINGS to the Settings file");
    let provider = env::var("CODEAGENT_TEST_MODEL_PROVIDER").ok();
    if let Some(window) = check_window(Path::new(&path), provider.as_deref()).await {
        println!(
            "provider={} model={} context_window={} max_input_tokens={:?} max_output_tokens={:?}",
            window.model.provider_id,
            window.model.model_id,
            window.context_window,
            window.max_input_tokens,
            window.max_output_tokens,
        );
    } else {
        println!("No declared context window for the selected Settings model");
    }
}
