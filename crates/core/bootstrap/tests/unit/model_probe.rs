use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use codeagent_plugin_cac_llm::{CacLlmPlugin, LlmRuntimePlugin};
use codeagent_plugin_model_custom::{
    CustomModelPlugin, CustomModelPluginConfig, CustomModels, CustomSettings,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::CallContext;
use core_contracts::{
    CustomModelGateway, ErrorCategory, KernelMessage, KernelModelRequest, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelListFuture, TextProviderIdentity,
};
use core_runtime_services::llm::LlmRuntimeService;
use model_access_contracts::{
    inference::{
        AdapterCall, AdapterMessage, Chunk, ChunkStream, ContentBlock, MessageContent, ModelReply,
        StopReason,
    },
    services::LlmRuntime,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;

struct FakeUpstream(Arc<AtomicUsize>);

impl model_providers_contracts::model_defaults::SettingsModelGateway for FakeUpstream {}

impl CustomModelGateway for FakeUpstream {
    fn list_models(&self) -> ModelListFuture<'_> {
        Box::pin(async { Ok(vec!["probe-model".into()]) })
    }

    fn model_adapter(&self, _: &str) -> io::Result<Arc<dyn ModelAdapter>> {
        Ok(Arc::new(Self(self.0.clone())))
    }
}

impl ModelAdapter for FakeUpstream {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            approval: Some(TextProviderIdentity {
                plugin_id: "probe-fixture".into(),
                plugin_version: "1".into(),
                config_digest: [1; 32],
            }),
            ..Default::default()
        }
    }

    fn protocol_profile(&self) -> Option<&str> {
        Some("openai-chat")
    }

    fn stream_structured(
        &self,
        call: AdapterCall,
        context: CallContext,
        remaining_tokens: u64,
    ) -> Result<ChunkStream, ErrorCategory> {
        let [
            AdapterMessage {
                content: MessageContent::Text(prompt),
                ..
            },
        ] = call.messages.as_slice()
        else {
            return Err(ErrorCategory::Validation);
        };
        let text_blocks: &[&str] = match prompt.as_str() {
            "Return Ready" => &["  Ready", " now.  "],
            "Return blank body" => &["  "],
            _ => return Err(ErrorCategory::Validation),
        };
        assert!(context.model_single_shot());
        assert_eq!(remaining_tokens, 256);
        self.0.fetch_add(1, Ordering::SeqCst);
        let mut content = vec![ContentBlock::Thinking {
            thinking: "Thinking stays out of the probe response.".into(),
            signature: None,
        }];
        content.extend(text_blocks.iter().map(|text| ContentBlock::Text {
            text: (*text).into(),
            citations: None,
            cache_control: None,
        }));
        let reply = ModelReply {
            message_id: None,
            content,
            usage: Default::default(),
            finish: StopReason::EndTurn,
        };
        Ok(Box::pin(futures_util::stream::iter([Chunk::Finish(Ok(
            reply,
        ))])))
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        assert!(context.model_single_shot());
        assert_eq!(context.subject_id.as_str(), "workspace-owner");
        assert_eq!(
            context.workspace_id.as_ref().map(|id| id.as_str()),
            Some("probe-workspace")
        );
        assert!(matches!(request.messages, [KernelMessage::User(_)]));
        assert_eq!(request.remaining_tokens, 256);
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(futures_util::stream::iter([ModelChunk::Finish(Err(
            ErrorCategory::RateLimited.into(),
        ))]))
    }
}

#[tokio::test]
async fn probe_uses_real_prepared_route_but_sends_once_and_checks_authorization() {
    let count = Arc::new(AtomicUsize::new(0));
    let settings = CustomSettings::parse(
        Some(
            br#"{
        "enterprise":{"providers":{"custom":{
            "apiBaseUrl":"https://example.test/v1","apiKey":"fixture-key",
            "mainModel":"primary-model","configuredModels":["probe-model"],"retry":{}
        }}}
    }"#,
        ),
        None,
    )
    .unwrap();
    let (default, providers) = settings
        .prepare_models_with_request_options(
            |_, _, _, _| Ok(Arc::new(FakeUpstream(count.clone()))),
            |_| panic!("probe fixture uses a plaintext credential"),
            false,
            false,
            |profile| profile == "openai-chat",
        )
        .unwrap()
        .unwrap();
    let mut runtime = BuiltinRuntime::new();
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(CacLlmPlugin, default)
        .await
        .unwrap();
    let custom = runtime
        .mount_service::<_, CustomModels>(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(providers),
        )
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "probe-workspace",
            "workspace-owner",
            directory.path().to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some("probe-test-token".into());
    state.bind_model_catalog(catalog);
    state.active_custom_models = Some(custom);
    let call = |token: &str| {
        Request::post("/api/v1/model-providers/custom/test?workspace=probe-workspace")
            .header(header::AUTHORIZATION, token)
            .body(Body::empty())
            .unwrap()
    };

    let unavailable = router(state.clone())
        .oneshot(call("Bearer probe-test-token"))
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(unavailable.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(
        body["reason"],
        "Test failed: custom model service is unavailable"
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);

    let inference = runtime
        .mount_service::<_, LlmRuntimeService>(LlmRuntimePlugin, ())
        .await
        .unwrap();
    state.bind_llm_runtime_service(inference);
    let app = router(state);
    let denied = app.clone().oneshot(call("Bearer wrong")).await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(count.load(Ordering::SeqCst), 0);

    let response = app
        .clone()
        .oneshot(call("Bearer probe-test-token"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["reason"], "Test failed: rate_limited");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    for (prompt, expected_reply) in [
        ("Return Ready", Some("Ready now.")),
        ("Return blank body", None),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/v2/provider/test?workspace=probe-workspace")
                    .header(header::AUTHORIZATION, "Bearer probe-test-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"provider": "custom", "model": "probe-model", "prompt": prompt})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["success"], expected_reply.is_some(), "{body}");
        assert_eq!(body["response"].as_str(), expected_reply);
        if expected_reply.is_some() {
            assert!(body["time"].as_f64().is_some());
        } else {
            assert_eq!(body["message"], "Test failed: model returned no text");
        }
    }
    assert_eq!(count.load(Ordering::SeqCst), 3);
}
