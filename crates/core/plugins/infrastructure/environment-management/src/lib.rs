//! 由 Core 业务插件声明、按消费方授权的环境变量服务。
mod descriptor;
mod host;
mod plugin;
mod registry;
mod store;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter,
};
pub use plugin::{Activation, EnvironmentConfig, EnvironmentManagementPlugin, Factory};

/// Standalone test binaries may construct consumers outside Core's normal startup.
/// Keep a single real Cordis activation for the lifetime of that test process.
#[cfg(feature = "test-support")]
pub fn ensure_test_environment() {
    static ACTIVE: std::sync::OnceLock<(tokio::runtime::Runtime, Activation)> =
        std::sync::OnceLock::new();
    ACTIVE.get_or_init(|| {
        std::thread::spawn(|| {
            let executor = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let activation = executor.block_on(async {
                let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
                let context = runtime.context();
                let activation = Factory
                    .activate(
                        &context,
                        EnvironmentManagementPlugin,
                        EnvironmentManagementPlugin::process_config(),
                    )
                    .await
                    .expect("mount environment plugin");
                EnvironmentManagementPlugin::ensure_ready(&context)
                    .await
                    .expect("register environment consumers");
                activation
            });
            (executor, activation)
        })
        .join()
        .expect("start test environment")
    });
}
