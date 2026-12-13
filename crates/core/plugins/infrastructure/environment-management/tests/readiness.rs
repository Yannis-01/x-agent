//! Keep the deliberately invalid declaration out of other test binaries.
#[path = "support/catalog.rs"]
mod support;
use codeagent_plugin_environment_management::{EnvironmentManagementPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use environment_management_contracts::{EnvironmentRegistry, Field};
use support::catalog;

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
    // 同一个运行时上连续两次失败，前一次的有效声明必须已经撤销。
    for _ in 0..2 {
        let activation = Factory
            .activate(&context, EnvironmentManagementPlugin, environment.clone())
            .await
            .unwrap();
        EnvironmentManagementPlugin::ensure_ready(&context)
            .await
            .unwrap_err();
        let entries = catalog(&context);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].field.name, KEY);
        activation.deactivate().await.unwrap();
        assert!(ENVIRONMENT.read(KEY).is_err());
        assert!(context.get::<EnvironmentRegistry>().is_err());
    }
}
