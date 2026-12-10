use codeagent_plugin_cac_llm::{Factory as CatalogFactory, LlmRuntimePlugin};
use codeagent_plugin_model_custom::{CustomModelConfig, CustomModels, Factory as CustomFactory};
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{
    CallContext, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelReply, TextProviderIdentity,
};
use core_runtime_services::llm::LlmRuntimeService;
use model_access_contracts::services::LlmRuntime;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::runtime::Handle;

struct ProbeAdapter(Arc<AtomicUsize>);

impl ModelAdapter for ProbeAdapter {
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

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        assert!(context.model_single_shot());
        assert_eq!(request.remaining_tokens, 256);
        assert!(matches!(request.messages, [KernelMessage::User(_)]));
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(futures_util::stream::iter([
            ModelChunk::TextDelta {
                block_index: 0,
                text: "Hello!".into(),
            },
            ModelChunk::Finish(Ok(ModelReply {
                action: ModelAction::Final("  Hello!  ".into()),
                usage: Default::default(),
            })),
        ]))
    }
}

#[tokio::test]
async fn probe_completes_once_through_the_prepared_model_route() {
    let config = CustomModelConfig::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/providers.json"),
    )
    .unwrap();
    let model = config.default_model().clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let adapter: Arc<dyn ModelAdapter> = Arc::new(ProbeAdapter(calls.clone()));
    let registration = config
        .prepare([(model.model_id.clone(), adapter)].into())
        .unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let catalog_fiber = CatalogFactory
        .activate(&context, model.clone())
        .await
        .unwrap();
    assert_eq!(
        catalog_fiber.ready().await.unwrap().state,
        FiberState::Active
    );
    let custom_fiber = CustomFactory
        .activate(&context, registration)
        .await
        .unwrap();
    assert_eq!(
        custom_fiber.ready().await.unwrap().state,
        FiberState::Active
    );
    let catalog = context
        .reflect()
        .get::<LlmRuntime>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let custom = context
        .reflect()
        .get::<CustomModels>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let inference_fiber = context.plugin(LlmRuntimePlugin, ()).await.unwrap();
    let inference = context
        .reflect()
        .get::<LlmRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();

    let reply = custom
        .probe(
            model.provider_id.clone().unwrap(),
            None,
            || catalog.providers(),
            |deadline| {
                inference.bind(
                    CallContext::new("probe".into(), "probe".into(), deadline, "owner".into()),
                    None,
                )
            },
            |_| unreachable!("fixture provider is visible"),
        )
        .await
        .unwrap_or_else(|_| panic!("the fixture probe should succeed"));
    assert_eq!(reply.text, "Hello!");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    inference_fiber.dispose().await.unwrap();
    custom_fiber.dispose().await.unwrap();
    catalog_fiber.dispose().await.unwrap();
}
