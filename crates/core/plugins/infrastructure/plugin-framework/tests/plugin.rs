use codeagent_plugin_plugin_framework::{BuiltinRuntime, Factory, PluginFrameworkPlugin};
use cordis_plugin_sdk::Runtime;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use core_runtime_services::PluginFrameworkService;
#[tokio::test]
async fn a_published_runtime_scope_stops_observation_when_its_generation_is_retired() {
    let owner = BuiltinRuntime::new();
    let observer = owner.health_observer();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, PluginFrameworkPlugin, observer)
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<PluginFrameworkService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(service.snapshot().unwrap().active_fibers, 0);
    assert!(
        activation
            .deactivate()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(service.snapshot().is_none());
    assert!(ctx.get::<PluginFrameworkService>().is_err());
}
