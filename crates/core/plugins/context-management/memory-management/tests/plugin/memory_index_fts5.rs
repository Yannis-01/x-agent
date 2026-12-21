//! SDV for memory-index-fts5 Cordis descriptor and factory ownership.

/// SDV for descriptor and factory ownership.
/// # Brief
/// Catalog resolves the plugin ID; a foreign component is rejected before apply.
#[tokio::test]
async fn sdv_descriptor_and_factory_guard() {
    use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
    struct Foreign;
    impl Plugin for Foreign {
        type Config = ();
        type Input = ();
        type PrepareError = std::convert::Infallible;
        type ApplyError = std::io::Error;
        fn name(&self) -> &str {
            "test.foreign.fts5"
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
        codeagent_plugin_memory_management::memory_index_fts5::PLUGIN_ID,
        "memory_management"
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = codeagent_plugin_memory_management::memory_index_fts5::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}
