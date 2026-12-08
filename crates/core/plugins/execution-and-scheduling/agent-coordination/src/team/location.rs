//! 运行位置层：把请求的运行位置解析成本期真实可用的后端。
//!
//! 本期只有一个后端（[`RuntimeBackend::InProcess`]）：成员由同进程的代理运行时驱动。分屏后端
//! （tmux / iTerm2）需要独立进程、控制通道与跨进程租约，是后置能力，因此**显式**请求分屏必须
//! 拒绝，绝不静默改走进程内——静默降级会让用户以为成员跑在独立终端页里，而实际上它和 leader
//! 共享同一个进程的生命周期。
//!
//! # 判定顺序（固定）
//!
//! 1. [`RuntimeLocation::InProcess`]：直接采用进程内后端。
//! 2. [`RuntimeLocation::Auto`]：落进程内。会话已经降级（
//!    [`TeamSessionState::location_degraded`]）时不再重新评估，直接保持进程内后端。
//! 3. [`RuntimeLocation::Tmux`] / [`RuntimeLocation::Iterm2`]：
//!    [`AgentCoordinationError::UnsupportedRuntime`]，`location` 取契约的序列化名
//!    （`tmux` / `iterm2`），错误文案因此自带用户能照着排查的位置名。
//!
//! # 降级标记归调用方
//!
//! 本层**绝不写** [`TeamSessionState`]：它按 `&TeamSessionState` 只读，也没有出参可以把"这次
//! 解析降级了"回传。理由有两个：
//!
//! - `Auto` 是唯一允许降级的入口，而"降级了"这件事要通知用户并只发生一次，属于会话级策略，
//!   由持有会话状态的协调器记录（它同时负责下一次巡检时读回标记）。
//! - 本层没有可探测的后端，因此 `Auto` 解析出的永远是进程内；把"是否降级"写进一个纯解析函数
//!   只会让状态有两个写者。
//!
//! 于是本期 `Auto` 与 `InProcess` 的可达结果相同，差别只在语义：前者允许将来接入探测，后者是
//! 用户明确指定、不允许降级。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::{RuntimeBackend, RuntimeLocation};

use super::types::TeamSessionState;

/// 运行位置适配端口：把请求的位置解析成本期真实可用的后端。
///
/// 只有一个同步方法且没有上游服务：解析是纯本地判定，不需要 future，也不会失败于 I/O。
/// 实现放进 `Arc<dyn LocationAdapter>`，协调器在派生成员时调用一次。
pub trait LocationAdapter: Send + Sync {
    /// 把请求的运行位置解析成本期真实可用的后端。
    ///
    /// `state` 是调用方持有的会话级状态，本层**只读**（见模块文档）：`Auto` 不会置位
    /// [`TeamSessionState::location_degraded`]，降级由调用方记录。
    ///
    /// # 错误
    ///
    /// 显式请求 `tmux` / `iterm2` 分屏返回 [`AgentCoordinationError::UnsupportedRuntime`]，
    /// `location` 是 `tmux` / `iterm2`。`Auto` 与 `InProcess` 从不失败。
    fn resolve_location(
        &self,
        requested: RuntimeLocation,
        state: &TeamSessionState,
    ) -> Result<RuntimeBackend, AgentCoordinationError>;
}

/// 本期唯一的运行位置适配器：一切都落在进程内。
///
/// 无状态、可随意克隆：它没有探测能力，也没有缓存——将来接入分屏探测时，探测结果应放在会话级
/// 状态里（就像 [`TeamSessionState::location_degraded`]），而不是这个适配器里。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InProcessLocation;

impl LocationAdapter for InProcessLocation {
    /// 见 [`LocationAdapter::resolve_location`]：按模块文档的固定顺序解析。
    fn resolve_location(
        &self,
        requested: RuntimeLocation,
        state: &TeamSessionState,
    ) -> Result<RuntimeBackend, AgentCoordinationError> {
        // 已降级：不再重新评估，直接保持进程内后端（本期没有可探测的分屏后端）。
        if matches!(requested, RuntimeLocation::Auto) && state.location_degraded {
            return Ok(RuntimeBackend::InProcess);
        }
        match requested {
            // `Auto` 与显式进程内都落在同一个后端；前者允许将来接入探测，后者不允许降级。
            RuntimeLocation::Auto | RuntimeLocation::InProcess => Ok(RuntimeBackend::InProcess),
            // 显式分屏请求必须失败：静默改走进程内会让用户以为成员跑在独立终端页里。
            RuntimeLocation::Tmux | RuntimeLocation::Iterm2 => Err(unsupported(requested)),
        }
    }
}

/// 拒绝一个本期无法提供的运行位置。
///
/// 契约的 `UnsupportedRuntime` 只有位置名一个字段，因此"需要独立进程与控制通道"这层说明放在
/// 这里：`location` 取序列化名（`tmux` / `iterm2`），错误文案因此自带用户能照着排查的位置名。
fn unsupported(location: RuntimeLocation) -> AgentCoordinationError {
    AgentCoordinationError::UnsupportedRuntime {
        location: location_name(location).to_owned(),
    }
}

/// 位置在拒绝文案里的稳定写法：契约的 `snake_case` 序列化名。
fn location_name(location: RuntimeLocation) -> &'static str {
    match location {
        RuntimeLocation::Auto => "auto",
        RuntimeLocation::InProcess => "in_process",
        RuntimeLocation::Tmux => "tmux",
        RuntimeLocation::Iterm2 => "iterm2",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/location/tests.rs"]
mod tests;
