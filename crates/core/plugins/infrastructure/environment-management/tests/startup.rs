use codeagent_plugin_environment_management::{
    EnvironmentManagementPlugin, EnvironmentRegistry, Factory, StartupEnvironment,
};
use cordis_plugin_sdk::Runtime;

#[tokio::test]
async fn only_thread_settings_are_registered_early_and_remain_visible_after_mount() {
    let startup = StartupEnvironment::read().unwrap();
    let again = StartupEnvironment::read().unwrap();
    assert_eq!(startup.workers, again.workers);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let host = Factory
        .activate(
            &context,
            EnvironmentManagementPlugin,
            EnvironmentManagementPlugin::process_config(),
        )
        .await
        .unwrap();
    EnvironmentManagementPlugin::ensure_ready(&context)
        .await
        .unwrap();
    let declarations = context
        .get::<EnvironmentRegistry>()
        .unwrap()
        .call(|registry, _| registry.catalog())
        .unwrap()
        .unwrap();
    assert_eq!(declarations.len(), 3);
    for (key, value) in [
        ("CODEAGENT_TOKIO_WORKER_THREADS", startup.workers),
        ("TOKIO_WORKER_THREADS", startup.tokio_workers),
        (
            "CODEAGENT_TOKIO_MAX_BLOCKING_THREADS",
            startup.blocking_threads,
        ),
    ] {
        assert_eq!(value, std::env::var(key).ok());
        assert!(declarations.iter().any(|item| {
            item.owner == "bootstrap.runtime"
                && item.file.ends_with("startup.rs")
                && item.field.name == key
                && item.line > 0
        }));
    }
    host.deactivate().await.unwrap();
}
