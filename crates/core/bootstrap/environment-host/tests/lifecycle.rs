//! These checks run in one process in sequence so concurrent test hosts cannot hide a leak.
use codeagent_environment_host::{run, with_environment};
use codeagent_plugin_environment_management::EnvironmentManagementPlugin;
use environment_management_contracts::Field;
use std::{io, panic::catch_unwind, time::Duration};

const KEY: &str = "TEST_HOST_LIFECYCLE_KEY";
environment_management_contracts::declare!("test_lifecycle", Field::new(KEY));

fn is_registered() -> bool {
    EnvironmentManagementPlugin::process_config()
        .catalog()
        .iter()
        .any(|entry| entry.field.name == KEY)
}

fn assert_released() {
    assert!(!is_registered());
    assert!(ENVIRONMENT.read(KEY).is_err());
}

#[test]
fn cancellation_and_unwinding_release_consumers_and_preserve_the_original_failure() {
    let panic = catch_unwind(|| {
        run::<()>(|| {
            assert!(is_registered());
            panic!("sync work failed")
        })
    })
    .unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"sync work failed"));
    assert_released();

    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    executor.block_on(async {
        let (started, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(with_environment::<()>(async move {
            assert!(is_registered());
            started.send(()).unwrap();
            std::future::pending().await
        }));
        ready.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(5), async {
            while is_registered() || ENVIRONMENT.read(KEY).is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled environment host still holds its registration");
        assert_released();

        let failed = tokio::spawn(with_environment::<()>(async {
            assert!(is_registered());
            panic!("async work failed")
        }))
        .await
        .unwrap_err()
        .into_panic();
        assert_eq!(failed.downcast_ref::<&str>(), Some(&"async work failed"));
        assert_released();

        let error = with_environment::<()>(async {
            ENVIRONMENT.read(KEY)?;
            Err(io::ErrorKind::InvalidData.into())
        })
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_released();
    });
}
