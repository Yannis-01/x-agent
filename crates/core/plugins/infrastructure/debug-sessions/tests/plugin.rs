use codeagent_plugin_debug_sessions::DebugSessionsPlugin;
use codeagent_plugin_plugin_framework::{BuiltinRuntime, PluginFrameworkPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};
use debug_sessions_contracts::DebugSessionsService;
#[tokio::test]
async fn debug_view_follows_its_runtime_scope_dependency_and_closes_old_handles() {
    let owner = BuiltinRuntime::new();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let debug = ctx
        .spawn(PreparedPlugin::prepare(DebugSessionsPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(debug.state().state, FiberState::Pending);
    let framework = ctx
        .spawn(PreparedPlugin::prepare(PluginFrameworkPlugin, owner.health_observer()).unwrap())
        .await
        .unwrap();
    assert_eq!(debug.ready().await.unwrap().state, FiberState::Active);
    let old = ctx
        .reflect()
        .get::<DebugSessionsService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(old.snapshot().is_some());
    framework.dispose().await.unwrap();
    assert_eq!(debug.ready().await.unwrap().state, FiberState::Pending);
    assert!(old.snapshot().is_none());
    assert!(ctx.get::<DebugSessionsService>().is_err());
    debug.dispose().await.unwrap();
}
