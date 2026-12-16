//! 分屏能力探测与 `auto` 决策链。
//!
//! 探测只读**一份进程启动期快照**（[`HostEnvironment`]），不在每次派生时重新读环境：同一会话里
//! 前后两次派生若落到不同后端，成员名册就会出现"同名成员一半在终端页、一半在进程内"的混合形态，
//! 排障时无从复现。快照由端口 [`RuntimeProbe`] 提供，测试注入不同快照即可覆盖全部分支。
//!
//! # `auto` 的固定顺序
//!
//! 1. 会话已降级（调用方传入的 `degraded`）→ 直接进程内，**不重复探测**；
//! 2. 非交互启动 → 进程内，降级原因 [`DegradeReason::NonInteractive`]；
//! 3. 已在 tmux 内 → [`RuntimeBackend::Tmux`]；
//! 4. macOS + iTerm2 → [`RuntimeBackend::Iterm2`]；
//! 5. 能另起外部 tmux → [`RuntimeBackend::Tmux`]；
//! 6. 都不成立 → 进程内，降级原因 [`DegradeReason::NoHost`]。
//!
//! 第 4 步排在第 5 步之前是设计口径：用户就在 iTerm2 里，把成员放进同一个窗口比另开一个 tmux
//! 会话更符合"分屏"的直觉。
//!
//! # 显式请求不降级
//!
//! `in_process` 恒定成功；`tmux` / `iterm2` 只检查对应后端的前置条件，不满足就返回
//! [`AgentCoordinationError::UnsupportedRuntime`]，`hint` 给出可操作说明。**不会**因为 tmux 不可用
//! 就把显式 `tmux` 请求改判成进程内——那会让用户以为成员跑在独立终端里，而实际与 leader 共享
//! 生命周期。
//!
//! # 宿主未配置成员宿主时
//!
//! 分屏后端需要成员宿主进程（第 20 篇设计 §6，S2 交付）。`host_configured = false` 时本层把
//! `auto` 一律解析成进程内（原因 [`DegradeReason::NoHost`]），显式分屏按
//! [`DegradeReason::HostNotConfigured`] 的提示拒绝：能力探测说"有 tmux"也没有意义，宿主不会
//! 拉起成员进程。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::{RuntimeBackend, RuntimeLocation};

/// 编译目标平台。分屏能力与平台强相关：Windows 没有 tmux 与 iTerm2。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostOs {
    /// Linux。
    Linux,
    /// macOS（iTerm2 分屏的唯一可用平台）。
    MacOs,
    /// Windows（只可能进程内）。
    Windows,
}

/// 返回当前编译目标平台。
pub const fn current_os() -> HostOs {
    #[cfg(target_os = "macos")]
    {
        HostOs::MacOs
    }
    #[cfg(target_os = "linux")]
    {
        HostOs::Linux
    }
    #[cfg(target_os = "windows")]
    {
        HostOs::Windows
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        HostOs::Linux
    }
}

/// 一次能力探测的结果：只读快照，不随运行期变化。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostEnvironment {
    /// 本次进程是否存在可以实时答复的调用方（`-p` 等一次性运行为 `false`）。
    ///
    /// 非交互时不能假设有人看着终端页，`auto` 因此直接落进程内。
    pub interactive: bool,
    /// 当前进程是否已经在一个 tmux 会话里（`TMUX` 变量存在）。
    pub inside_tmux: bool,
    /// 是否能另起一个外部 tmux 会话（`tmux` 可执行文件可解析）。
    pub tmux_available: bool,
    /// 当前进程是否跑在 iTerm2 的终端里（macOS 的 `TERM_PROGRAM=iTerm.app`）。
    pub inside_iterm2: bool,
    /// 编译目标平台。
    pub os: HostOs,
}

impl HostEnvironment {
    /// 一个只可能进程内的快照：非交互、没有任何分屏设施。
    ///
    /// 用于"宿主没有配置成员宿主"与单元测试的默认输入；字段仍可逐个覆盖。
    pub const fn in_process_only() -> Self {
        Self {
            interactive: false,
            inside_tmux: false,
            tmux_available: false,
            inside_iterm2: false,
            os: HostOs::Linux,
        }
    }
}

impl Default for HostEnvironment {
    /// 最保守的默认快照：只可能进程内（与 [`HostEnvironment::in_process_only`] 一致）。
    fn default() -> Self {
        Self::in_process_only()
    }
}

/// 提供能力探测快照的端口。
///
/// 生产实现是装配期取好的 [`StaticProbe`]；测试替换成别的快照。探测是只读且无失败的：读不到
/// 某个环境事实就按"不具备该能力"处理，不让一次探测失败挡住派生。
pub trait RuntimeProbe: Send + Sync {
    /// 返回本次进程的能力快照。
    fn environment(&self) -> HostEnvironment;
}

/// 直接把一份快照当探测结果的实现。
///
/// 装配期取快照、运行期不再重读环境，这是有意的：见模块文档"探测只读一份进程启动期快照"。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StaticProbe(pub HostEnvironment);

impl RuntimeProbe for StaticProbe {
    /// 原样返回构造时给定的快照。
    fn environment(&self) -> HostEnvironment {
        self.0
    }
}

/// `auto` 降级成进程内的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DegradeReason {
    /// 非交互启动：没有可以实时答复、也看不见终端页的调用方。
    NonInteractive,
    /// 本机没有任何可用的分屏设施（既不在 tmux 内，也没有 tmux，也没有 iTerm2）。
    NoHost,
    /// 探测到了分屏设施，但这一版没有配置成员宿主，无法把成员进程拉起来。
    HostNotConfigured,
}

impl DegradeReason {
    /// 返回稳定的小写下划线写法，用于日志属性与展示。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NonInteractive => "non_interactive",
            Self::NoHost => "no_host",
            Self::HostNotConfigured => "host_not_configured",
        }
    }
}

/// 一次运行位置解析的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    /// 实际采用的成员后端。
    pub backend: RuntimeBackend,
    /// `auto` 降级成进程内的原因；显式请求与非降级解析为 `None`。
    pub degraded: Option<DegradeReason>,
}

/// 解析请求的运行位置。
///
/// `degraded` 是调用方持有的会话级降级标记：已降级的 `auto` 不再重复探测（也不重复通知）。
/// `host_configured` 表示宿主是否配置了分屏成员宿主；`false` 时不会返回分屏后端。
///
/// # 错误
///
/// 显式请求 `tmux` / `iterm2` 而本机不具备该后端时返回
/// [`AgentCoordinationError::UnsupportedRuntime`]，`hint` 给出可操作说明。`auto` 与
/// `in_process` 从不失败。
pub fn select_backend(
    requested: RuntimeLocation,
    environment: &HostEnvironment,
    degraded: bool,
    host_configured: bool,
) -> Result<Selection, AgentCoordinationError> {
    match requested {
        RuntimeLocation::InProcess => Ok(Selection {
            backend: RuntimeBackend::InProcess,
            degraded: None,
        }),
        RuntimeLocation::Auto => {
            if degraded {
                return Ok(in_process(None));
            }
            if !host_configured {
                return Ok(in_process(Some(DegradeReason::HostNotConfigured)));
            }
            if !environment.interactive {
                return Ok(in_process(Some(DegradeReason::NonInteractive)));
            }
            if environment.inside_tmux {
                return Ok(split(RuntimeBackend::Tmux));
            }
            if environment.os == HostOs::MacOs && environment.inside_iterm2 {
                return Ok(split(RuntimeBackend::Iterm2));
            }
            if environment.tmux_available {
                return Ok(split(RuntimeBackend::Tmux));
            }
            Ok(in_process(Some(DegradeReason::NoHost)))
        }
        RuntimeLocation::Tmux => {
            if !host_configured {
                return Err(unsupported("tmux", HOST_NOT_CONFIGURED_HINT));
            }
            if environment.inside_tmux || environment.tmux_available {
                Ok(split(RuntimeBackend::Tmux))
            } else {
                Err(unsupported("tmux", TMUX_HINT))
            }
        }
        RuntimeLocation::Iterm2 => {
            if !host_configured {
                return Err(unsupported("iterm2", HOST_NOT_CONFIGURED_HINT));
            }
            if environment.os == HostOs::MacOs && environment.inside_iterm2 {
                Ok(split(RuntimeBackend::Iterm2))
            } else {
                Err(unsupported("iterm2", ITERM2_HINT))
            }
        }
    }
}

/// 显式 `tmux` 但本机没有 tmux 时的提示。
const TMUX_HINT: &str = "install tmux and start the agent inside a tmux session, or run it with --teammate-mode in-process";
/// 显式 `iterm2` 但当前不是 macOS + iTerm2 时的提示。
const ITERM2_HINT: &str = "iTerm2 split panes require macOS and a session started from iTerm2; use tmux or in-process instead";
/// 这一版没有配置成员宿主时的提示。
const HOST_NOT_CONFIGURED_HINT: &str =
    "this build runs team members in-process only; no split-pane member host is configured";

/// 返回一个后端在错误载荷与档案里的稳定写法（契约的 `snake_case` 序列化名）。
pub fn backend_name(backend: RuntimeBackend) -> &'static str {
    match backend {
        RuntimeBackend::InProcess => "in_process",
        RuntimeBackend::Tmux => "tmux",
        RuntimeBackend::Iterm2 => "iterm2",
    }
}

/// 构造一个进程内的解析结果。
fn in_process(degraded: Option<DegradeReason>) -> Selection {
    Selection {
        backend: RuntimeBackend::InProcess,
        degraded,
    }
}

/// 构造一个分屏后端的解析结果。
fn split(backend: RuntimeBackend) -> Selection {
    Selection {
        backend,
        degraded: None,
    }
}

/// 构造一个"该后端不受支持"的错误。
fn unsupported(location: &str, hint: &str) -> AgentCoordinationError {
    AgentCoordinationError::UnsupportedRuntime {
        location: location.to_owned(),
        hint: Some(hint.to_owned()),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/probe/tests.rs"]
mod tests;
