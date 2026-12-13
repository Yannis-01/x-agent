//! Keep the deliberately invalid declaration out of other test binaries.
use codeagent_environment_host::{run, with_environment};
use codeagent_plugin_environment_management::EnvironmentManagementPlugin;
use environment_management_contracts::Field;
use std::time::Duration;

const KEY: &str = "TEST_HOST_READY_KEY";
environment_management_contracts::declare!("test_ready", Field::new(KEY));

mod invalid {
    use super::*;
    environment_management_contracts::declare!("test_invalid", Field::new("BAD=KEY"));
}

fn assert_released() {
    assert!(ENVIRONMENT.read(KEY).is_err());
    assert!(
        !EnvironmentManagementPlugin::process_config()
            .catalog()
            .iter()
            .any(|entry| entry.field.name == KEY)
    );
}

#[test]
fn failing_consumer_prevents_work_and_releases_sibling_consumers() {
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    executor.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            with_environment::<()>(async { panic!("async work ran with an invalid declaration") }),
        )
        .await
        .expect("host did not settle after a failed declaration")
        .unwrap_err();
    });
    assert_released();

    run::<()>(|| panic!("sync work ran with an invalid declaration")).unwrap_err();
    assert_released();
}
