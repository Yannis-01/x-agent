//! 当前值登记组件经工厂挂载与退役的生命周期用例。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

use codeagent_plugin_observability_service::{CurrentValuesPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use observability_service_contracts::services::CurrentValueRegistrationService;

/// SDV for mounting and retiring the component through the factory
/// # Brief
/// Mount the component through `observability_service`'s factory, look the service up, retire it
/// and look it up again.
#[tokio::test]
async fn sdv_factory_mounts_and_retires_current_values_component() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let activation = Factory
        .activate(&context, CurrentValuesPlugin, None)
        .await
        .unwrap();
    assert!(context.get::<CurrentValueRegistrationService>().is_ok());
    activation.deactivate().await.unwrap();
    assert!(context.get::<CurrentValueRegistrationService>().is_err());
}
