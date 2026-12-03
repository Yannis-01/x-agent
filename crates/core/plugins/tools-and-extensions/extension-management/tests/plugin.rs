use codeagent_plugin_extension_management::{
    HostCompatibility, ManagedPluginError, PluginManagerPlugin, PluginManagerService,
    TrustedKeyRing,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};

#[tokio::test]
async fn manager_verifies_installs_and_rejects_retired_handles() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let handle = ctx
        .spawn(PreparedPlugin::prepare(PluginManagerPlugin, HostCompatibility::default()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<PluginManagerService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let home = tempfile::tempdir().unwrap();
    let trust = TrustedKeyRing::default();

    assert!(service.new_router().is_ok());
    assert!(service.open_installation(home.path()).is_ok());
    assert!(matches!(
        service.verify_package(b"not a signed zip", &trust),
        Err(ManagedPluginError::Verification(_))
    ));

    handle.dispose().await.unwrap();
    assert!(ctx.get::<PluginManagerService>().is_err());
    assert!(matches!(
        service.new_router(),
        Err(ManagedPluginError::Unavailable)
    ));
}
