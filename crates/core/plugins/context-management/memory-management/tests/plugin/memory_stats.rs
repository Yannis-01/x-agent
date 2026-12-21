//! SDV for memory-stats Cordis descriptor and factory ownership.

use context_management_contracts::memory::{MemoryIndexService, MemoryStatsService};

/// SDV for descriptor and factory ownership plus service isolation.
/// # Brief
/// Catalog resolves plugin ID; foreign component is rejected before apply.
#[tokio::test]
async fn sdv_descriptor_factory_and_memory_index_is_unrelated() {
    use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
    struct Foreign;
    impl Plugin for Foreign {
        type Config = ();
        type Input = ();
        type PrepareError = std::convert::Infallible;
        type ApplyError = std::io::Error;
        fn name(&self) -> &str {
            "test.foreign.stats"
        }
        fn prepare(&self, (): ()) -> Result<(), Self::PrepareError> {
            Ok(())
        }
        fn inject(&self, (): &()) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
            Ok(())
        }
    }
    assert_eq!(
        codeagent_plugin_memory_management::memory_stats::PLUGIN_ID,
        "memory_management"
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = codeagent_plugin_memory_management::memory_stats::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_ne!(
        <MemoryStatsService as cordis_rs::Service>::NAME,
        <MemoryIndexService as cordis_rs::Service>::NAME
    );
}
