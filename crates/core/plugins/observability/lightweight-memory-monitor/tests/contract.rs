//! 工厂拒绝属于其他逻辑插件的组件；错误在 `prepare` 执行任何工作之前返回。

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};

struct Foreign;

impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.foreign.component"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        panic!("foreign component must not be prepared")
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), io::Error> {
        panic!("foreign component must be applied")
    }
}

/// SDV for the factory ownership check
/// # Brief
/// Activate a component from another crate and read the error kind.
#[tokio::test]
async fn sdv_factory_rejects_component_from_another_logical_owner_before_prepare() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = codeagent_plugin_lightweight_memory_monitor::Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}
