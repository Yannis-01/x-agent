//! Cordis 适配入口：生命周期、事件注册与代次控制集中于此。
//!
//! 插件挂载时读取配置模块的服务、权限插件的目录查询服务和执行插件的
//! 运行时服务，注册工具执行事件的处理，并在停止时等待在途调用结束。

pub mod directory_scope;
pub mod factory;
pub mod interceptor;
pub mod runtime;
pub mod settings;

pub use factory::{Activation, Factory};

use crate::{
    command::CommandLimits,
    orchestrator::Orchestrator,
    settings::SandboxSettings,
    state::InFlightCalls,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use permission_contracts::directory_scope::SessionDirectoryScopeService;
use sandbox_execution_contracts::SandboxRuntimeService;
use std::{io, num::NonZeroUsize, sync::Arc};

/// 可信 bootstrap 配置。
#[derive(Clone, Debug)]
pub struct SandboxOrchestrationConfig {
    /// 传给命令的环境变量，与传给命令工具的值相同。
    pub env: subprocess_contracts::SubprocessEnvironment,
    /// 命令输出的上限。
    pub output_limit_bytes: NonZeroUsize,
    /// 同时处理的调用上限；达到后新的调用直接报错，不等待。
    pub max_in_flight: NonZeroUsize,
}

/// 沙箱业务插件。
pub struct SandboxOrchestrationPlugin;

impl Plugin for SandboxOrchestrationPlugin {
    type Config = SandboxOrchestrationConfig;
    type Input = SandboxOrchestrationConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.sandbox.orchestration"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    /// 配置模块、权限插件和执行插件都是可选依赖：缺少其中任何一个时，
    /// 插件照常挂载，只是命令都不会进沙箱。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<SettingsProvider>()
            .optional::<SessionDirectoryScopeService>()
            .optional::<SandboxRuntimeService>()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let settings = self::settings::mount(&ctx, SandboxSettings::default())?;
        let Some(scope) = ctx.service_snapshot::<SessionDirectoryScopeService>().ok() else {
            // 没有权限插件：没有会话目录，就不接管任何命令。
            return Ok(());
        };
        let Some(runtime) = ctx.service_snapshot::<SandboxRuntimeService>().ok() else {
            // 没有执行插件：不接管任何命令。
            return Ok(());
        };
        let orchestrator = Arc::new(Orchestrator::new(
            settings,
            Arc::new(directory_scope::CordisDirectoryScope::new((*scope).clone())),
            Arc::new(runtime::CordisSandboxRuntime::new((*runtime).clone())),
            CommandLimits {
                env: config.env.clone(),
                output_limit_bytes: config.output_limit_bytes.get() as u64,
            },
        ));
        let in_flight = Arc::new(InFlightCalls::new(config.max_in_flight.get()));
        interceptor::register(&ctx, Arc::clone(&orchestrator), Arc::clone(&in_flight))?;
        let retiring = Arc::clone(&in_flight);
        ctx.defer("sandbox in-flight calls", move || async move {
            retiring.retire().await;
            Ok::<(), std::io::Error>(())
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}