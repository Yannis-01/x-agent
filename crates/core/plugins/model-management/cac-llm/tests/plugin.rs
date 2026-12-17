//! 通过独立插件验证目录身份、旧端口语义和退役边界。

mod support;

use codeagent_plugin_cac_llm::{
    CatalogConfig, CatalogPlugin, LlmRuntimePlugin, ModelPortPlugin, ProviderRegistration,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::ModelRef;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelProvider, KernelModelRequest,
    ModelAction, ModelFailure, ModelReply, ModelRouteScope, ModelUsage, TextProviderIdentity,
};
use core_runtime_services::llm::LlmRuntimeService;
use model_access_contracts::{
    inference::{CoreError, ModelTargetOptions, PrepareCallOptions},
    services::ModelCatalogService,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

const USAGE: ModelUsage = ModelUsage {
    input_tokens: 5,
    output_tokens: 2,
    cached_input_tokens: 1,
    cost_micros: 7,
};

struct MeasuredProvider(Arc<AtomicUsize>);

impl KernelModelProvider for MeasuredProvider {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        assert_eq!(context.subject_id.as_str(), "owner");
        if request.remaining_tokens == 0 {
            return Err(ErrorCategory::ResourceExhausted);
        }
        Ok(())
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(identity([1; 32]))
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(identity([2; 32]))
    }

    fn pins_dispatch_configuration(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        self.preflight(&request, &context)?;
        self.0.fetch_add(1, Ordering::Relaxed);
        if request.remaining_tokens < USAGE.output_tokens {
            return Err(
                ModelFailure::from(ErrorCategory::ResourceExhausted).with_usage(Some(USAGE))
            );
        }
        Ok(ModelReply {
            action: ModelAction::Final("fixture".into()),
            usage: USAGE,
        })
    }
}

fn identity(config_digest: [u8; 32]) -> TextProviderIdentity {
    TextProviderIdentity {
        plugin_id: "fixture.provider".into(),
        plugin_version: "1".into(),
        config_digest,
    }
}

#[tokio::test]
async fn catalog_keeps_provider_identity_for_same_model_id() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let first_calls = Arc::new(AtomicUsize::new(0));
    let second_calls = Arc::new(AtomicUsize::new(0));
    let model_ref = |provider_id: &str| ModelRef {
        provider_id: Some(provider_id.into()),
        model_id: "shared".into(),
    };
    let registration = |id: &str, calls: &Arc<AtomicUsize>| ProviderRegistration {
        id: id.into(),
        name: id.into(),
        models: [("shared".into(), MeasuredProvider(calls.clone()))].into(),
    };
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                CatalogPlugin::default(),
                CatalogConfig {
                    default: model_ref("first"),
                    providers: vec![
                        registration("first", &first_calls),
                        registration("second", &second_calls),
                    ],
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<ModelCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(catalog.default_model(), &model_ref("first"));
    assert_eq!(catalog.providers().len(), 2);
    assert!(catalog.resolve(&model_ref("unknown")).is_none());
    let provider = catalog.resolve(&model_ref("second")).unwrap();
    let invocation = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    );
    let inference_fiber = context
        .spawn(PreparedPlugin::prepare(LlmRuntimePlugin, ()).unwrap())
        .await
        .unwrap();
    let inference = context
        .reflect()
        .get::<LlmRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let wrong_scope = ModelRouteScope::new("other", None);
    assert!(matches!(
        inference.bind(invocation.clone(), Some(&wrong_scope)),
        Err(CoreError::PermissionDenied)
    ));
    let scoped = inference.bind(invocation.clone(), None).unwrap();
    let prepared = scoped
        .prepare_call(
            Some(PrepareCallOptions {
                target: Some(ModelTargetOptions {
                    route: Some("second".into()),
                    model_id: Some("shared".into()),
                }),
                controls: None,
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(prepared.model_info.model, model_ref("second"));
    assert_eq!(second_calls.load(Ordering::Relaxed), 0);
    let messages = [KernelMessage::User("shared model".into())];
    let request = |remaining_tokens| KernelModelRequest {
        messages: &messages,
        remaining_tokens,
        remaining_cost_micros: 100,
    };
    let reply = provider
        .complete(request(64), invocation.clone())
        .await
        .unwrap();
    assert_eq!(reply.usage, USAGE);
    let measured = provider
        .complete(request(1), invocation.clone())
        .await
        .unwrap_err();
    assert_eq!(measured.category, ErrorCategory::ResourceExhausted);
    assert_eq!(measured.usage, Some(USAGE));
    assert_eq!(first_calls.load(Ordering::Relaxed), 0);
    assert_eq!(second_calls.load(Ordering::Relaxed), 2);
    let mut bound = catalog.bind_model(&model_ref("second")).unwrap();
    fiber.dispose().await.unwrap();
    inference_fiber.settle().await.unwrap();
    assert!(context.get::<LlmRuntimeService>().is_err());
    assert!(matches!(
        inference.bind(invocation.clone(), None),
        Err(CoreError::Unavailable { .. })
    ));
    assert!(scoped.prepare_call(None, None).await.is_err());
    assert!(context.get::<ModelCatalogService>().is_err());
    assert!(catalog.resolve(&model_ref("second")).is_none());
    assert!(matches!(
        bound.dispatch_chunks(request(64), invocation),
        Err(ErrorCategory::Unavailable)
    ));
    assert_eq!(second_calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn model_port_service_publishes_prepares_and_retires() {
    use agent_runtime_contracts::agent_kernel::AgentKernelModelPortService;
    use core_contracts::agent_kernel::ModelBlock;
    use support::model_port::{ObserverMode, RecordingObserver, ScriptProvider};

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let model_ref = ModelRef {
        provider_id: Some("mock".into()),
        model_id: "script-model".into(),
    };
    let registration = ProviderRegistration {
        id: "mock".into(),
        name: "mock".into(),
        models: [("script-model".into(), ScriptProvider(calls.clone()))].into(),
    };
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                CatalogPlugin::default(),
                CatalogConfig {
                    default: model_ref.clone(),
                    providers: vec![registration],
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let port_fiber = context
        .spawn(PreparedPlugin::prepare(ModelPortPlugin, None).unwrap())
        .await
        .unwrap();
    let service = context.get::<AgentKernelModelPortService>().unwrap();
    let request = support::model_port::prepare_request("turn-p", "run-p");
    let expected_attempt = request.attempt_id.clone();
    let observer = RecordingObserver::new(ObserverMode::Accept);
    let prepared = service
        .call_async(|svc, _| async move { svc.api.prepare(request, observer).await })
        .await
        .unwrap()
        .unwrap();
    // prepare 零出站：目录 Provider 尚未被调用。
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let reply = prepared
        .complete(core_contracts::CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.content, vec![ModelBlock::Text("fixture".into())]);
    assert_eq!(reply.attempt_id, expected_attempt);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    port_fiber.dispose().await.unwrap();
    assert!(context.get::<AgentKernelModelPortService>().is_err());
    fiber.dispose().await.unwrap();
}
