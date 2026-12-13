//! The command and service runtimes can overlap inside one Core process.
use codeagent_plugin_environment_management::{Activation, EnvironmentManagementPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use environment_management_contracts::Field;

const KEY: &str = "TEST_PLUGIN_USER_OPTION";
environment_management_contracts::declare!("native_option", Field::new(KEY));

async fn mount() -> Activation {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let activation = Factory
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
    activation
}

#[tokio::test]
async fn native_readers_follow_their_runtimes_and_only_expose_declared_options() {
    let environment = EnvironmentManagementPlugin::process_config();
    assert!(ENVIRONMENT.read(KEY).is_err());
    let command = mount().await;
    let service = mount().await;
    let catalog = environment.catalog();
    assert_eq!(catalog.len(), 2);
    assert!(
        catalog
            .iter()
            .all(|d| d.field.name == KEY && d.file.ends_with("native_consumers.rs"))
    );
    assert_eq!(ENVIRONMENT.read(KEY).unwrap(), std::env::var_os(KEY));
    assert_eq!(ENVIRONMENT.read("PATH").unwrap(), None);
    service.deactivate().await.unwrap();
    assert_eq!(environment.catalog().len(), 1);
    assert_eq!(ENVIRONMENT.read(KEY).unwrap(), std::env::var_os(KEY));
    command.deactivate().await.unwrap();
    assert!(environment.catalog().is_empty());
    assert!(ENVIRONMENT.read(KEY).is_err());
}
