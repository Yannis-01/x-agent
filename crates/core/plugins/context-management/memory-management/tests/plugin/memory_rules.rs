//! SDV for memory-rules plugin lifecycle and ownership.
use std::{convert::Infallible, io};

use codeagent_plugin_memory_management::memory_rules::{
    DESCRIPTOR, Factory, MemoryRulesConfig, MemoryRulesPlugin, PLUGIN_ID,
};
use context_management_contracts::memory::MemoryRulesService;
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, Service};

struct Foreign;
impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.foreign.memory-rules"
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
    assert_eq!(DESCRIPTOR.plugin_id, "memory_management");
    assert_eq!(MemoryRulesService::NAME, "codeagent.memory.rules");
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
    let fiber = context
        .plugin(
            MemoryRulesPlugin,
            MemoryRulesConfig {
                home_dir: Some(temp.path().to_path_buf()),
                user_settings_enabled: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(context.get::<MemoryRulesService>().is_ok());
    fiber.dispose().await.unwrap();
    assert!(context.get::<MemoryRulesService>().is_err());
    fs.dispose().await.unwrap();
}
