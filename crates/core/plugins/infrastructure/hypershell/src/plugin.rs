//! Cordis 适配入口：生命周期、Service 发布与代次控制集中于此。
//!
//! bootstrap 始终挂载本插件。插件初始化时启动 HyperShell 的常驻进程；启动
//! 失败不影响 CodeAgent 启动，只是把 HyperShell 报告为不可用。发布的
//! Service 是 `SandboxRuntimeService`（`codeagent.sandbox.runtime`）。

use crate::{
    backend::{SharedBackend, hypershell::HyperShellBackend, wrsb::WinRestrictedBackend},
    daemon::HypershellDaemon,
    layout::SandboxLayout,
    registry::LocalSandboxRuntime,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use sandbox_execution_contracts::SandboxRuntimeService;
use std::{io, num::NonZeroUsize, path::PathBuf, sync::Arc, time::Duration};

pub mod factory;
pub use factory::{Activation, Factory};

/// 可信 bootstrap 配置。无产品默认值，全部由宿主显式给出。
#[derive(Clone, Debug)]
pub struct SandboxRuntimeConfig {
    /// 沙箱程序所在的 `sandbox` 文件夹；为空时按内核所在位置推算。
    pub programs_directory: Option<PathBuf>,
    /// WinRestrictedSandbox 的状态目录；为空时使用 CodeAgent 的默认位置。
    pub state_directory: Option<PathBuf>,
    /// job.wait 单次轮询预算，协议上限 1000ms。
    pub poll_timeout_ms: u64,
    /// 同时运行的命令上限；达到后拒绝新的命令，不排队。
    pub max_in_flight: NonZeroUsize,
    /// 守护进程关停宽限；超时升级 kill 并报告退休失败。
    pub shutdown_grace: Duration,
}

impl SandboxRuntimeConfig {
    fn validate(&self) -> Result<(), io::Error> {
        if self.poll_timeout_ms > 1000 || self.shutdown_grace.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "poll budget must be within 0..=1000ms and shutdown grace positive",
            ));
        }
        Ok(())
    }
}

/// 沙箱执行插件。
pub struct SandboxRuntimePlugin;

impl Plugin for SandboxRuntimePlugin {
    type Config = SandboxRuntimeConfig;
    type Input = SandboxRuntimeConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SandboxRuntimeService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.validate()?;
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let layout = match (&config.programs_directory, &config.state_directory) {
            (Some(programs), Some(state)) => {
                let kernel = programs
                    .parent()
                    .map(PathBuf::from)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "programs_directory has no parent"))?;
                SandboxLayout::new(kernel, state.clone())
            }
            // Tests and hosts that name only one location still get the derived other.
            _ => SandboxLayout::detect()?,
        };
        let hypershell_binary = layout.hypershell();
        let daemon = if hypershell_binary.is_file() {
            match HypershellDaemon::start(
                &hypershell_binary,
                None,
                None,
                &std::env::current_dir()?,
            )
            .await
            {
                Ok(daemon) => Some(Arc::new(daemon)),
                // A sandbox that cannot start is reported as unavailable; it
                // must not keep the host from starting.
                Err(_) => None,
            }
        } else {
            None
        };
        let retiring = daemon.clone();
        let grace = config.shutdown_grace;
        ctx.defer("sandbox runtime", move || async move {
            match retiring {
                Some(daemon) => daemon.shutdown(grace).await,
                None => Ok(()),
            }
        })
        .map_err(io::Error::other)?;
        let mut backends: Vec<SharedBackend> = Vec::new();
        backends.push(Arc::new(match &daemon {
            Some(daemon) => HyperShellBackend::running(Arc::clone(daemon), config.poll_timeout_ms),
            None => HyperShellBackend::not_running(),
        }));
        if cfg!(windows) {
            backends.push(Arc::new(WinRestrictedBackend::new(
                layout.win_restricted(),
                layout.state_directory().to_path_buf(),
            )));
        }
        let runtime = LocalSandboxRuntime::new(backends, config.max_in_flight.get());
        ctx.provide(Arc::new(SandboxRuntimeService::new(runtime)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}