use codeagent_plugin_identity_and_credentials::{DeviceCredentialsPlugin, Factory};
use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use identity_and_credentials_contracts::services::DeviceCredentials;
use std::{fs::File, sync::Arc};
#[tokio::test]
async fn device_identity_requires_real_storage_and_retires_previously_published_handles() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let store = ctx
        .spawn(
            PreparedPlugin::prepare(SqliteStoragePlugin, SqliteStore::open_in_memory().unwrap())
                .unwrap(),
        )
        .await
        .unwrap();
    let lock = Arc::new(File::open(std::env::current_exe().unwrap()).unwrap());
    let identity = Factory
        .activate(&ctx, DeviceCredentialsPlugin, lock)
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<DeviceCredentials>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    service
        .register_device("fixture-device", "fixture-owner", "fixture-keychain")
        .unwrap();
    identity.deactivate().await.unwrap();
    assert!(
        service
            .register_device("later-device", "fixture-owner", "fixture-keychain")
            .is_err()
    );
    assert!(ctx.get::<DeviceCredentials>().is_err());
    store.dispose().await.unwrap();
}
