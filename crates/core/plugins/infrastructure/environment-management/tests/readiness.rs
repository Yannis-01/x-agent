//! Keep the deliberately invalid declaration out of other test binaries.
use codeagent_plugin_environment_management::{EnvironmentManagementPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use environment_management_contracts::Field;

const KEY: &str = "TEST_HOST_READY_KEY";
environment_management_contracts::declare!("test_ready", Field::new(KEY));

mod invalid {
    use super::*;
    environment_management_contracts::declare!("test_invalid", Field::new("BAD=KEY"));
}

#[tokio::test]
async fn failed_registration_prevents_readiness_and_shutdown_releases_other_consumers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentManagementPlugin::process_config();
    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment.clone())
        .await
        .unwrap();
    EnvironmentManagementPlugin::ensure_ready(&context)
        .await
        .unwrap_err();
    activation.deactivate().await.unwrap();
    assert!(ENVIRONMENT.read(KEY).is_err());
    assert!(environment.catalog().is_empty());
}
