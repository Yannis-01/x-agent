//! Logical Core lifecycle ports; implementations and generations stay in plugins.
use agent_runtime_activity::DetachedWritePermit;
use cordis_rs::Service;
use core_contracts::runtime_diagnostics::{CoreCliCommand, CoreFiberHealth};
use std::{ffi::OsStr, sync::Arc};

pub trait CorePrimitivesBackend: Send + Sync + 'static {
    fn admit_mount(&self) -> Option<DetachedWritePermit>;
    fn is_active(&self) -> bool;
}
#[derive(Clone)]
pub struct CorePrimitivesService(Arc<dyn CorePrimitivesBackend>);
impl CorePrimitivesService {
    pub fn new(backend: impl CorePrimitivesBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn admit_mount(&self) -> Option<DetachedWritePermit> {
        self.0.admit_mount()
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
}
impl Service for CorePrimitivesService {
    const NAME: &'static str = "codeagent.core.primitives";
}

/// 本次进程的启动方式。宿主在挂载业务插件之前确定，运行期间不变。
///
/// 判定与客户端类型对应：一次性的 CLI 运行（`codeagent -p` / `--print`）没有可以实时
/// 答复的用户，属于非交互式启动；终端 TUI、SDK、`serve`、托管服务以及没有声明的嵌入式
/// 宿主都属于交互式启动。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LaunchMode {
    #[default]
    Interactive,
    NonInteractiveCli,
}

impl LaunchMode {
    /// 是否为一次性的非交互式 CLI 运行。
    pub fn is_non_interactive(self) -> bool {
        self == Self::NonInteractiveCli
    }
    /// 是否存在可以实时答复的调用方。
    pub fn is_interactive(self) -> bool {
        !self.is_non_interactive()
    }
}

pub trait LaunchContextBackend: Send + Sync + 'static {
    fn launch_mode(&self) -> LaunchMode;
}
/// 进程级启动上下文。它描述宿主如何启动本进程，与单次输入或单个会话无关；
/// 需要它的插件把本服务声明为可选依赖。
#[derive(Clone)]
pub struct LaunchContextService(Arc<dyn LaunchContextBackend>);
impl LaunchContextService {
    pub fn new(backend: impl LaunchContextBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// 直接按启动方式发布，宿主不需要另行提供后端。
    pub fn for_mode(mode: LaunchMode) -> Self {
        Self::new(mode)
    }
    pub fn mode(&self) -> LaunchMode {
        self.0.launch_mode()
    }
    /// 是否为一次性的非交互式 CLI 运行。
    pub fn is_non_interactive(&self) -> bool {
        self.mode().is_non_interactive()
    }
    /// 是否存在可以实时答复的调用方。
    pub fn is_interactive(&self) -> bool {
        self.mode().is_interactive()
    }
}
impl LaunchContextBackend for LaunchMode {
    fn launch_mode(&self) -> LaunchMode {
        *self
    }
}
impl Service for LaunchContextService {
    const NAME: &'static str = "codeagent.launch-context";
}
/// 读取本次进程的启动方式。调用方须在 `inject` 中声明 `optional::<LaunchContextService>()`；
/// 宿主没有发布时按交互式处理。
pub fn launch_mode(ctx: &cordis_rs::PluginRunContext) -> LaunchMode {
    ctx.service_snapshot::<LaunchContextService>()
        .map_or(LaunchMode::Interactive, |launch| launch.mode())
}

pub trait RuntimeSnapshotBackend: Send + Sync + 'static {
    fn snapshot(&self) -> Option<CoreFiberHealth>;
}
#[derive(Clone)]
pub struct PluginFrameworkService(Arc<dyn RuntimeSnapshotBackend>);
impl PluginFrameworkService {
    pub fn new(backend: impl RuntimeSnapshotBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn snapshot(&self) -> Option<CoreFiberHealth> {
        self.0.snapshot()
    }
}
impl Service for PluginFrameworkService {
    const NAME: &'static str = "codeagent.plugin.framework";
}

pub trait CliCommandsBackend: Send + Sync + 'static {
    fn classify(&self, first: Option<&OsStr>) -> Option<CoreCliCommand>;
}
#[derive(Clone)]
pub struct CliCommandsService(Arc<dyn CliCommandsBackend>);
impl CliCommandsService {
    pub fn new(backend: impl CliCommandsBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn classify(&self, first: Option<&OsStr>) -> Option<CoreCliCommand> {
        self.0.classify(first)
    }
}
impl Service for CliCommandsService {
    const NAME: &'static str = "codeagent.cli.integration";
}
