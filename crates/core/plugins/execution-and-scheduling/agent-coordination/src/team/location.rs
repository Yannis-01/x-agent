//! 运行位置层：把请求的运行位置解析成本宿主真实可用的后端。
//!
//! 解析口径全部在 [`probe::select_backend`]：本层只负责把"会话级降级标记 + 探测快照 + 宿主是否
//! 配置了成员宿主"三样输入凑齐，并把结果原样交给协调器。
//!
//! # 降级标记归调用方
//!
//! 本层**绝不写** [`TeamSessionState`]：它按 `&TeamSessionState` 只读，也没有出参以外的写路径。
//! 理由与 v1 相同：
//!
//! - `auto` 是唯一允许降级的入口，而"降级了"要通知用户并只发生一次，属于会话级策略，由持有会话
//!   状态的协调器记录（它同时负责下一次派生时读回标记）。
//! - 本层返回的 [`Selection::degraded`] 就是"这次解析降级了"的回传：协调器据此置位并通知，
//!   不需要第二个写者。
//!
//! # 宿主未配置成员宿主时
//!
//! 分屏后端需要独立进程与成员宿主（见 `20-split-pane-backend.md`，S2 交付）。这一版装配传入
//! `host_configured = false`：`auto` 落进程内并给出降级原因，显式分屏按"这一版只有进程内"拒绝，
//! 文案仍是可操作的。等成员宿主接通后，装配只需把它改成 `true` 并注入真实探测快照。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::RuntimeLocation;

use super::probe::{HostEnvironment, RuntimeProbe, Selection, select_backend};
use super::types::TeamSessionState;

/// 运行位置适配端口：把请求的位置解析成本宿主真实可用的后端。
///
/// 只有一个同步方法且没有上游服务：解析是纯本地判定，不需要 future，也不会失败于 I/O。
/// 实现放进 `Arc<dyn LocationAdapter>`，协调器在派生成员时调用一次。
pub trait LocationAdapter: Send + Sync {
    /// 把请求的运行位置解析成本宿主真实可用的后端。
    ///
    /// `state` 是调用方持有的会话级状态，本层**只读**（见模块文档）：`auto` 不会置位
    /// [`TeamSessionState::location_degraded`]，降级由调用方按 [`Selection::degraded`] 记录。
    ///
    /// # 错误
    ///
    /// 显式请求 `tmux` / `iterm2` 而本机不具备该后端时返回
    /// [`AgentCoordinationError::UnsupportedRuntime`]，`hint` 给出可操作说明。`auto` 与
    /// `in_process` 从不失败。
    fn resolve_location(
        &self,
        requested: RuntimeLocation,
        state: &TeamSessionState,
    ) -> Result<Selection, AgentCoordinationError>;
}

/// 按能力快照解析运行位置的适配器。
///
/// 无状态、可随意克隆：探测快照在构造时固定，运行期不再重读环境（见 [`super::probe`] 模块文档）。
pub struct ProbingLocation {
    /// 装配期取好的能力快照。
    probe: Arc<dyn RuntimeProbe>,
    /// 宿主是否配置了分屏成员宿主；`false` 时不会返回分屏后端。
    host_configured: bool,
}

impl ProbingLocation {
    /// 用一份探测快照与"成员宿主是否已配置"构造适配器。
    pub fn new(probe: Arc<dyn RuntimeProbe>, host_configured: bool) -> Self {
        Self {
            probe,
            host_configured,
        }
    }

    /// 构造一个"只可能进程内"的适配器：用给定的快照做探测，但按未配置成员宿主解析。
    ///
    /// 装配与测试都用它表达"这一版没有成员宿主"；显式分屏仍然被拒绝，只是原因从"本机没有 tmux"
    /// 变成"这一版只支持进程内"。
    pub fn hostless(probe: Arc<dyn RuntimeProbe>) -> Self {
        Self::new(probe, false)
    }

    /// 构造一个"只可能进程内"的适配器，并把快照固定成最保守的形态。
    ///
    /// 只给不关心探测细节的调用方（如集成用例的默认装配）使用。
    pub fn conservative() -> Self {
        Self::hostless(Arc::new(super::probe::StaticProbe(
            HostEnvironment::in_process_only(),
        )))
    }
}

impl LocationAdapter for ProbingLocation {
    /// 见 [`LocationAdapter::resolve_location`]：判定口径在 [`probe::select_backend`]。
    fn resolve_location(
        &self,
        requested: RuntimeLocation,
        state: &TeamSessionState,
    ) -> Result<Selection, AgentCoordinationError> {
        select_backend(
            requested,
            &self.probe.environment(),
            state.location_degraded,
            self.host_configured,
        )
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/location/tests.rs"]
mod tests;
