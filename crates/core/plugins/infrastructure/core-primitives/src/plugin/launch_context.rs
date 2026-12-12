//! Publishes how the host launched this process, ahead of every business plugin.
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_runtime_services::{LaunchContextService, LaunchMode};
use std::{convert::Infallible, sync::Arc};

pub struct LaunchContextPlugin;

impl Plugin for LaunchContextPlugin {
    /// 宿主判定的启动方式。
    type Config = LaunchMode;
    type Input = LaunchMode;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        LaunchContextService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    /// 启动方式在进程存续期间不变，发布一次即可；读取方把它声明为可选依赖。
    async fn apply(&self, ctx: PluginRunContext, mode: &Self::Input) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(LaunchContextService::for_mode(*mode)))?;
        Ok(())
    }
}
