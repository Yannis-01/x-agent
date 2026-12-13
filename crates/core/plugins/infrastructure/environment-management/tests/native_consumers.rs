//! 两个本地服务可共享进程环境，各自的声明随服务退役。
#[path = "support/catalog.rs"]
mod support;
use codeagent_plugin_environment_management::{Activation, EnvironmentManagementPlugin, Factory};
use cordis_plugin_sdk::{Context, Runtime};
use environment_management_contracts::{Field, native::NativeConsumer};
use std::io::ErrorKind;
use support::catalog;

const KEY: &str = "TEST_PLUGIN_USER_OPTION";
environment_management_contracts::declare!("native_option", Field::new(KEY));

async fn mount() -> (Activation, Context) {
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
    (activation, context)
}

#[tokio::test]
async fn native_readers_follow_their_runtimes_and_only_expose_declared_options() {
    assert_eq!(
        ENVIRONMENT.read(KEY).unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    let (first, context) = mount().await;
    let (second, _) = mount().await;
    // 同名同字段的未注册声明不能借用其他插件的上下文。
    let duplicate = NativeConsumer::new("native_option", || vec![Field::new(KEY)]);
    assert_eq!(
        duplicate.read(KEY).unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    assert_eq!(
        duplicate.integer(KEY).unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    let entries = catalog(&context);
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|d| d.field.name == KEY && d.file.ends_with("native_consumers.rs"))
    );
    assert_eq!(ENVIRONMENT.read(KEY).unwrap(), std::env::var_os(KEY));
    assert_eq!(ENVIRONMENT.read("PATH").unwrap(), None);
    second.deactivate().await.unwrap();
    assert_eq!(catalog(&context).len(), 1);
    assert_eq!(ENVIRONMENT.read(KEY).unwrap(), std::env::var_os(KEY));
    first.deactivate().await.unwrap();
    assert_eq!(
        ENVIRONMENT.read(KEY).unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    // 重挂后只能看到当前代次的声明，旧代次的注册不能残留。
    let (next, next_context) = mount().await;
    assert_eq!(catalog(&next_context).len(), 1);
    next.deactivate().await.unwrap();
}
