//! Cordis 适配入口：配置读取、状态构建、`PerfRecorderService` 发布与 HTTP 路由登记。
//! HTTP 服务可选：未挂载时插件仍发布记录服务（埋点照记），只是没有路由。
//! 代次退役时停采样器（对齐旧 `unref`：不阻止进程退出，也不遗留任务）。

pub mod factory;
pub use factory::{Activation, Factory};

use crate::config::PerfConfig;
use crate::state::PerfState;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use core_runtime_services::http_server::HttpServerService;
use std::{convert::Infallible, io, sync::Arc};

/// perf 监控插件本体：独立进程诊断，不发布业务消费的服务，不接入任何业务路径。
pub struct PerfMonitorPlugin;

/// 插件名（路由与生命周期标识，非服务槽）。
pub(crate) const PLUGIN_NAME: &str = "observability.perf_monitor";

/// 激活失败的归因。
#[derive(Debug, thiserror::Error)]
pub enum ActivationError {
    /// 服务发布或代次资源失败。
    #[error(transparent)]
    Resources(#[from] ResourceError),
    /// HTTP 路由登记失败。
    #[error("perf monitor HTTP registration failed: {0}")]
    Http(#[from] io::Error),
}

impl Plugin for PerfMonitorPlugin {
    type Config = PerfConfig;
    type Input = PerfConfig;
    type PrepareError = Infallible;
    type ApplyError = ActivationError;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 可选：HTTP 服务挂载时登记五条 perf 路由。
        InjectSpec::none().optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let state = PerfState::new(config.clone());
        // 命令的 HTTP 边界随本代次登记：登记失败即激活失败（与命令目录同一约定）。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            crate::http::register(&context, &registrar, &state)?;
        }
        // 退役：停采样与清理任务。缓冲随状态一起消亡（新代次新缓冲）。
        let retiring = state;
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                retiring.disable();
            })
            .map_err(ResourceError::from)?;
        Ok(())
    }
}
