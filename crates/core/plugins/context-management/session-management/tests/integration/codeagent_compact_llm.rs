//! compact-llm 的 Cordis 适配：启动时把引擎注册进 compact 插槽并发布自己的服务。

use crate::support;

use std::sync::{Arc, Mutex};

use codeagent_plugin_session_management::plugin::codeagent::compact_llm::CompactLlmPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactEngine, CompactError, CompactRequest, CompactionCommitted, CompactionFailure,
};
use context_management_contracts::session_management::service::compact::{
    CompactLlmService, CompactService,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{PluginRunContext, ResourceError, Service};
use core_contracts::SessionId;

#[derive(Clone, Default)]
struct FakeCompact {
    engine: Arc<Mutex<Option<Box<dyn CompactEngine>>>>,
}

impl FakeCompact {
    fn has_engine(&self) -> bool {
        self.engine.lock().unwrap().is_some()
    }
}

impl CompactApi for FakeCompact {
    fn request_compaction<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        Box::pin(async { panic!("the registration test never requests a compaction") })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        Box::pin(async { Err(CompactError::Engine("not used".to_owned())) })
    }

    fn register_engine(&self, engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        let mut slot = self.engine.lock().unwrap();
        if slot.is_some() {
            return Err(CompactError::EngineAlreadyRegistered);
        }
        *slot = Some(engine);
        Ok(())
    }
}

async fn mount_compact(context: cordis_plugin_sdk::Context, compact: FakeCompact) {
    context
        .plugin(
            FunctionPlugin::new(
                "test.compact",
                move |run: PluginRunContext, compact: Arc<FakeCompact>| async move {
                    run.provide(Arc::new(CompactService {
                        api: Box::new((*compact).clone()),
                    }))?;
                    Ok::<_, ResourceError>(())
                },
            ),
            compact,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn compact_llm_registers_its_engine_and_publishes_its_service() {
    let (_runtime, root) = support::runtime();
    let compact = FakeCompact::default();
    mount_compact(root.clone(), compact.clone()).await;

    root.plugin(CompactLlmPlugin, ()).await.unwrap();

    assert!(compact.has_engine());
    assert!(root.get::<CompactLlmService>().is_ok());
}

#[tokio::test]
async fn plugin_does_not_publish_its_service_without_compact() {
    let (_runtime, root) = support::runtime();

    let _ = root.plugin(CompactLlmPlugin, ()).await;

    assert!(root.get::<CompactLlmService>().is_err());
}

#[test]
fn plugin_name_is_the_contract_service_name() {
    assert_eq!(CompactLlmService::NAME, "codeagent.compact.llm");
}
