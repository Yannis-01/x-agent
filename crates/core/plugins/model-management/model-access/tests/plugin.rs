//! 模型端口的可用性、精确身份和用量行为通过运行时公开接口验证。

use codeagent_plugin_model_access::{ModelProviderPlugin, ModelProviderService};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{
    KernelMessage, KernelModelProvider, KernelModelRequest, ModelAction, ModelFailure, ModelReply,
    ModelUsage, TextProviderIdentity,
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
async fn model_service_preserves_ports_and_usage_and_rejects_stale_dispatch() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(ModelProviderPlugin::new(), MeasuredProvider(calls.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    let mounted = context
        .reflect()
        .get::<ModelProviderService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let original = mounted.as_ref().clone();
    let invocation = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    );
    let message = [KernelMessage::User("model fixture".into())];
    let call = |remaining_tokens| KernelModelRequest {
        messages: &message,
        remaining_tokens,
        remaining_cost_micros: 100,
    };

    assert_eq!(
        original.text_provider_identity().unwrap().config_digest,
        [1; 32]
    );
    assert_eq!(
        original.approval_provider_identity().unwrap().config_digest,
        [2; 32]
    );
    assert!(original.pins_dispatch_configuration());
    assert_eq!(
        original.preflight(&call(0), &invocation),
        Err(ErrorCategory::ResourceExhausted)
    );
    let response = original
        .complete(call(64), invocation.clone())
        .await
        .unwrap();
    assert!(matches!(response.action, ModelAction::Final(text) if text == "fixture"));
    assert_eq!(response.usage, USAGE);
    let measured = original
        .complete_measured(call(64), invocation.clone())
        .await
        .unwrap_err();
    assert_eq!(measured.category, ErrorCategory::ResourceExhausted);
    assert_eq!(measured.usage, Some(USAGE));

    fiber.restart().await.unwrap();
    assert_eq!(
        original.preflight(&call(64), &invocation),
        Err(ErrorCategory::Unavailable)
    );
    assert!(matches!(
        original.complete(call(64), invocation.clone()).await,
        Err(ErrorCategory::Unavailable)
    ));
    let retired = original
        .complete_measured(call(64), invocation.clone())
        .await
        .unwrap_err();
    assert_eq!(retired.category, ErrorCategory::Unavailable);
    assert_eq!(retired.usage, None);
    assert_eq!(
        original.approval_provider_identity().unwrap().config_digest,
        [2; 32]
    );
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    let replacement = context
        .reflect()
        .get::<ModelProviderService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(replacement.complete(call(64), invocation).await.is_ok());
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    fiber.dispose().await.unwrap();
}
