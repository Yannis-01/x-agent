use cordis_loader::{LoaderConfig, LoaderPlugin, PluginLoader};
use cordis_rs::{PreparedPlugin, Runtime};

#[tokio::test]
async fn static_host_rejects_native_loading_without_publishing_a_service() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(LoaderPlugin, LoaderConfig::new(directory.path().into()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(root.lookup_service::<PluginLoader>().is_err());
    assert!(root.loader().is_err());
    assert!(format!("{:?}", fiber.state()).contains("Failed"));
    fiber.dispose().await.unwrap();
    assert!(runtime.snapshot().fibers.is_empty());
}
