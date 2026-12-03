//! 通过独立插件验证目录身份、旧端口语义和退役边界。

use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::ModelRef;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelProvider, KernelModelRequest,
    ModelAction, ModelFailure, ModelReply, ModelUsage, TextProviderIdentity,
};
use model_access_contracts::services::ModelCatalogService;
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
    ) -> Result<ModelReply, ErrorCategory> {
        self.preflight(&request, &context)?;
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(ModelReply {
            action: ModelAction::Final("fixture".into()),
            usage: USAGE,
        })
    }

    async fn complete_measured(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        self.preflight(&request, &context)?;
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(ModelFailure {
            category: ErrorCategory::ResourceExhausted,
            usage: Some(USAGE),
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
        provider_id: provider_id.into(),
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
        .get::<ModelCatalogService>(cordis_plugin_sdk::ServiceVisibility::Published)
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
    let messages = [KernelMessage::User("shared model".into())];
    let request = || KernelModelRequest {
        messages: &messages,
        remaining_tokens: 64,
        remaining_cost_micros: 100,
    };
    let reply = provider
        .complete(request(), invocation.clone())
        .await
        .unwrap();
    assert_eq!(reply.usage, USAGE);
    let measured = provider
        .complete_measured(request(), invocation.clone())
        .await
        .unwrap_err();
    assert_eq!(measured.category, ErrorCategory::ResourceExhausted);
    assert_eq!(measured.usage, Some(USAGE));
    assert_eq!(first_calls.load(Ordering::Relaxed), 0);
    assert_eq!(second_calls.load(Ordering::Relaxed), 2);
    let mut prepared = catalog.prepare_call(&model_ref("second")).unwrap();
    fiber.dispose().await.unwrap();
    assert!(context.get::<ModelCatalogService>().is_err());
    assert!(catalog.resolve(&model_ref("second")).is_none());
    let retired = prepared.complete(request(), invocation).await.unwrap_err();
    assert_eq!(retired.category, ErrorCategory::Unavailable);
    assert_eq!(second_calls.load(Ordering::Relaxed), 2);
}
