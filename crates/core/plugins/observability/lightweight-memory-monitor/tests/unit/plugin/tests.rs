//! 插件入口的单元测试：挂载真实的插件，核对采样关闭时读取器从未被构造。
//! 当前值登记服务是必需依赖，因此先挂载真实的登记组件。

use crate::platform::self_reader_calls;
use codeagent_plugin_observability_service::{CurrentValuesPlugin, Factory as ValuesFactory};
use observability_service_contracts::services::CurrentValueRegistrationService;

async fn mount() -> (
    cordis_plugin_sdk::Runtime,
    crate::Activation,
    crate::MemorySampleStore,
) {
    codeagent_plugin_environment_management::ensure_test_environment();
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    ValuesFactory
        .activate(&context, CurrentValuesPlugin, None)
        .await
        .unwrap();
    let plugin = crate::LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = crate::Factory
        .activate(&context, plugin, Default::default())
        .await
        .unwrap();
    (runtime, activation, store)
}

/// UT for a disabled sampler
/// # Brief
/// Mount the plugin with every configuration variable unset; no reader is constructed and no metric is registered.
#[tokio::test]
async fn ut_disabled_sampling_never_constructs_a_reader() {
    let before = self_reader_calls();
    let (runtime, _activation, store) = mount().await;
    assert_eq!(before, self_reader_calls());
    assert_eq!(None, store.latest());
    assert_eq!(
        None,
        store.lifecycle(lightweight_memory_monitor_contracts::LifecycleTrigger::Startup)
    );
    let stats = runtime
        .context()
        .get::<CurrentValueRegistrationService>()
        .unwrap()
        .call(|service, _| service.stats())
        .unwrap();
    assert_eq!(0, stats.live_registrations);
}
