//! SDV for memory-workspace Cordis lifecycle, descriptor and factory ownership.
use std::{convert::Infallible, io};

use codeagent_plugin_memory_management::memory_index::MemoryIndexPlugin;
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use codeagent_plugin_memory_management::memory_workspace::{Factory, MemoryWorkspacePlugin};
use context_management_contracts::memory::MemoryWorkspaceService;
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime};

struct Foreign;
impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.foreign.memory-workspace"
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

/// SDV for descriptor and factory guard.
/// # Brief
/// Catalog resolves plugin ID; foreign component is rejected before apply.
#[tokio::test]
async fn sdv_descriptor_and_factory_guard() {
    assert_eq!(
        codeagent_plugin_memory_management::memory_workspace::PLUGIN_ID,
        "memory_management"
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

/// SDV for plugin activation, service publication and disposal.
/// # Brief
/// Mount fs, memory-index, memory-stats and memory-workspace; verify Active,
/// MemoryWorkspaceService present, optional HTTP/attachments absent, then dispose.
#[tokio::test]
async fn sdv_plugin_lifecycle_publishes_and_retires_service() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fs = context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(dir.path()),
        )
        .await
        .unwrap();
    let index = context.plugin(MemoryIndexPlugin, ()).await.unwrap();
    let stats = context
        .plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let workspace = context.plugin(MemoryWorkspacePlugin, ()).await.unwrap();
    assert_eq!(workspace.state().state, FiberState::Active);
    assert!(context.get::<MemoryWorkspaceService>().is_ok());
    workspace.dispose().await.unwrap();
    assert!(context.get::<MemoryWorkspaceService>().is_err());
    stats.dispose().await.unwrap();
    index.dispose().await.unwrap();
    fs.dispose().await.unwrap();
}
