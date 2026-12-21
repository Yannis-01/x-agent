//! Plugin lifecycle, descriptor and factory ownership tests.

use std::{convert::Infallible, io};

use codeagent_plugin_memory_management::memory_eliminate::{
    Factory, MemoryEliminatePlugin, PLUGIN_ID,
};
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use context_management_contracts::memory::MemoryEliminateService;
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, Service};

struct Foreign;

impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.foreign.memory-eliminate"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), io::Error> {
        Ok(())
    }
}

#[test]
fn descriptor_and_slot_identity() {
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(MemoryEliminateService::NAME, "codeagent.memory.eliminate");
}

#[tokio::test]
async fn factory_rejects_foreign_component() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn lifecycle_publishes_and_retires_service() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fs = context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(temp.path()),
        )
        .await
        .unwrap();
    let stats = context
        .plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let fiber = context.plugin(MemoryEliminatePlugin, ()).await.unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    let service = context.get::<MemoryEliminateService>().unwrap();
    let config = service
        .call(|service, _| service.eviction_config())
        .unwrap();
    assert_eq!(config.max_files, 150_i32);
    fiber.dispose().await.unwrap();
    assert!(context.get::<MemoryEliminateService>().is_err());
    stats.dispose().await.unwrap();
    fs.dispose().await.unwrap();
}
