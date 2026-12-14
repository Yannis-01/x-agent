//! 验证注册期间的可见性、挂载失败后的回滚与重新挂载。
#[path = "support/catalog.rs"]
mod support;
use codeagent_plugin_environment_management::{EnvironmentManagementPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter, Field,
};
use std::{
    io::ErrorKind,
    sync::atomic::{AtomicUsize, Ordering},
};
use support::catalog;

const FIRST: &str = "TEST_READY_FIRST";
const SECOND: &str = "TEST_READY_SECOND";

environment_management_contracts::declare!("test_first", field(FIRST));
mod other {
    use super::*;
    environment_management_contracts::declare!("test_second", field(SECOND));
}

// 链接顺序不固定。第一次挂载只让第二个注册失败，再次挂载时两者都合法。
static CALLS: AtomicUsize = AtomicUsize::new(0);
fn field(name: &str) -> Field {
    match CALLS.fetch_add(1, Ordering::SeqCst) {
        1 => return Field::new("BAD=KEY"),
        3 => {
            // 第二轮挂载仍在进行。先完成注册的组件也不能提前读取。
            let earlier = if name == FIRST {
                other::ENVIRONMENT.read(SECOND)
            } else {
                ENVIRONMENT.read(FIRST)
            };
            assert_eq!(earlier.unwrap_err().kind(), ErrorKind::NotConnected);
        }
        _ => {}
    }
    Field::new(name)
}

#[tokio::test]
async fn failed_mount_rolls_back_and_the_same_runtime_can_mount_again() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let environment = EnvironmentManagementPlugin::process_config();
    let assert_unavailable = || {
        assert!(context.get::<EnvironmentRegistry>().is_err());
        assert!(context.get::<EnvironmentProvider>().is_err());
        assert!(context.get::<EnvironmentWriter>().is_err());
        assert_eq!(
            ENVIRONMENT.read(FIRST).unwrap_err().kind(),
            ErrorKind::NotConnected
        );
        assert_eq!(
            other::ENVIRONMENT.read(SECOND).unwrap_err().kind(),
            ErrorKind::NotConnected
        );
    };

    let failed = Factory
        .activate(&context, EnvironmentManagementPlugin, environment.clone())
        .await;
    assert!(failed.is_err());
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    assert_unavailable();

    let activation = Factory
        .activate(&context, EnvironmentManagementPlugin, environment)
        .await
        .unwrap();
    assert_eq!(CALLS.load(Ordering::SeqCst), 4);
    assert_eq!(catalog(&context).len(), 2);
    assert_eq!(ENVIRONMENT.read(FIRST).unwrap(), std::env::var_os(FIRST));
    assert_eq!(
        other::ENVIRONMENT.read(SECOND).unwrap(),
        std::env::var_os(SECOND)
    );
    activation.deactivate().await.unwrap();
    assert_unavailable();
}
