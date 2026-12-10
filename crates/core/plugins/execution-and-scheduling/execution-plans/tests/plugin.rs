//! 插件生命周期：在真实 Cordis 运行时上挂载与卸载，并检验装配方拒绝跨 L2 的组件。

use codeagent_plugin_execution_plans::{ExecutionPlansPlugin, Factory};
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};

/// 归属另一个逻辑插件的 Cordis 组件；任何生命周期方法被调用都说明顺序错了。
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
        panic!("foreign component must not be applied")
    }
}

#[tokio::test]
async fn the_plugin_mounts_and_unmounts_on_a_real_runtime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let activation = Factory
        .activate(&context, ExecutionPlansPlugin, ())
        .await
        .expect("the plugin is mounted");

    // `activate` 等到组件就绪才返回：此时它应当处于活动状态，而不是停在等待依赖上。
    assert_eq!(
        activation.fiber().state().state,
        FiberState::Active,
        "a plugin without services reaches the active state"
    );

    let report = activation
        .deactivate()
        .await
        .expect("the plugin is unmounted");
    assert!(
        report.cleanup_failures.is_empty(),
        "unmounting a plugin that registered nothing has nothing to clean up"
    );
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
}

#[tokio::test]
async fn the_factory_rejects_a_component_from_another_logical_owner() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("a component from another logical plugin is rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn the_plugin_declares_no_upstream_service() {
    assert!(
        ExecutionPlansPlugin.inject(&()).entries().is_empty(),
        "this generation neither requires nor optionally uses any service"
    );
}
