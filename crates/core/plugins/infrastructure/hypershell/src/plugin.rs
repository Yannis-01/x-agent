//! Cordis 适配入口：生命周期、Service 发布与代次控制集中于此。
//!
//! bootstrap 挂载本插件并提供 `HypershellConfig`（可信配置，
//! 模型不可触达）：守护进程二进制、策略来源、workspace 与预算。
//! 提供的 Service 与 local-subprocess-executor 同名同型：
//! `SubprocessExecutorService`（`codeagent.process.subprocess`），
//! 由 bootstrap 决定挂哪个 provider。

use crate::{daemon::HypershellDaemon, executor::HypershellExecutor};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use std::{
    ffi::OsStr,
    io,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessExecutorService,
    SubprocessFuture, SubprocessHandle, SubprocessSpec,
};

pub mod factory;
pub use factory::{Activation, Factory};

/// 可信 bootstrap 配置。无产品默认值，全部由宿主显式给出。
#[derive(Clone, Debug)]
pub struct HypershellConfig {
    /// hypershell 二进制的绝对路径；由运行环境分发，不由本仓构建。
    pub binary: PathBuf,
    /// 可信注册表 profile 名与完整 v1 TOML 恰选其一；均省略用默认。
    pub profile: Option<String>,
    pub policy_source: Option<String>,
    /// 工具工作区（对应 tool-shell 的 trusted cwd）。
    pub workspace: PathBuf,
    /// job.wait 单次轮询预算，协议上限 1000ms。
    pub poll_timeout_ms: u64,
    /// 并发在途 job 上限；满则拒绝接纳，不排队。
    pub max_in_flight: NonZeroUsize,
    /// 守护进程关停宽限；超时升级 kill 并报告退休失败。
    pub shutdown_grace: Duration,
}

impl HypershellConfig {
    fn validate(&self) -> Result<(), SubprocessError> {
        if !self.binary.is_absolute() || self.binary.as_os_str().is_empty() {
            return Err(SubprocessError::InvalidSpec {
                detail: "hypershell binary must be an absolute path".into(),
            });
        }
        if !self.workspace.is_absolute() {
            return Err(SubprocessError::InvalidSpec {
                detail: "hypershell workspace must be an absolute path".into(),
            });
        }
        if self.poll_timeout_ms > 1000 || self.shutdown_grace.is_zero() {
            return Err(SubprocessError::InvalidSpec {
                detail: "poll budget must be within 0..=1000ms and shutdown grace positive".into(),
            });
        }
        Ok(())
    }
}

pub struct HypershellPlugin;
impl Plugin for HypershellPlugin {
    type Config = HypershellConfig;
    type Input = HypershellConfig;
    type PrepareError = SubprocessError;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SubprocessExecutorService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.validate()?;
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let daemon = Arc::new(
            HypershellDaemon::start(
                &config.binary,
                config.profile.as_deref(),
                config.policy_source.as_deref(),
                &config.workspace,
            )
            .await
            .map_err(io::Error::other)?,
        );
        let scope = Arc::new(ScopeGate {
            closed: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            limit: config.max_in_flight.get(),
        });
        // 代次退休：拒绝新接纳，回收守护进程并确认退出。
        let retiring_daemon = Arc::clone(&daemon);
        let retiring_scope = Arc::clone(&scope);
        let grace = config.shutdown_grace;
        ctx.defer("hypershell daemon", move || async move {
            retiring_scope.closed.store(true, Ordering::Release);
            retiring_daemon.shutdown(grace).await
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SubprocessExecutorService::new(ScopedView {
            executor: HypershellExecutor::new(Arc::clone(&daemon), config.poll_timeout_ms),
            scope,
            generation: ctx.cancellation(),
        })))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 代次接纳门：关闭后拒绝新调用；在途 job 由守护进程关停统一回收。
struct ScopeGate {
    closed: AtomicBool,
    in_flight: AtomicUsize,
    limit: usize,
}

impl ScopeGate {
    fn admit(&self, generation: &GenerationCancellation) -> Result<Admission<'_>, SubprocessError> {
        if self.closed.load(Ordering::Acquire) || generation.is_cancelled() {
            return Err(SubprocessError::Unavailable);
        }
        let current = self.in_flight.fetch_add(1, Ordering::AcqRel);
        if current >= self.limit {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return Err(SubprocessError::Unavailable);
        }
        Ok(Admission(self))
    }
}

struct Admission<'a>(&'a ScopeGate);
impl Drop for Admission<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 发布给 Cordis 的代次视图：实际执行由 executor 负责，
/// 本层只做接纳控制和代次可用性判断。
struct ScopedView {
    executor: HypershellExecutor,
    scope: Arc<ScopeGate>,
    generation: GenerationCancellation,
}

impl SubprocessExecutor for ScopedView {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        Box::pin(async move {
            if self.generation.is_cancelled() || self.scope.closed.load(Ordering::Acquire) {
                return Err(SubprocessError::Unavailable);
            }
            self.executor.resolve_executable(command, env).await
        })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        let _admission = self.scope.admit(&self.generation)?;
        self.executor.spawn(spec)
    }
}
