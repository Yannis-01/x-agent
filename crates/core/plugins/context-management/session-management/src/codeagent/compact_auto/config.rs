//! compact-auto 的环境配置、阈值推导与四档告警判定。
//!
//! 阈值口径按设计：自动压缩阈值默认取有效上下文窗口减 13000；百分比覆写只能下调；
//! 告警/错误阈值各再减 20000；阻塞上限默认取窗口减 3000，可被绝对 token 覆写。

use context_management_contracts::context_management::session_management::compact::TokenWarningState;
use context_management_contracts::execution_and_scheduling::agent_runtime::agentloop::QuerySource;

/// 自动压缩阈值与上下文窗口之间的保留缓冲。
pub const AUTOCOMPACT_BUFFER_TOKENS: u64 = 13_000;
/// 告警阈值与自动压缩阈值之间的缓冲。
pub const WARNING_THRESHOLD_BUFFER_TOKENS: u64 = 20_000;
/// 错误阈值与自动压缩阈值之间的缓冲。
pub const ERROR_THRESHOLD_BUFFER_TOKENS: u64 = 20_000;
/// 阻塞上限与上下文窗口之间的保留缓冲。
pub const BLOCKING_BUFFER_TOKENS: u64 = 3_000;
/// 连续非 abort 失败达到该次数后，本会话跳过后续自动压缩。
pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// 自动压缩配置：环境变量按进程启动读取，测试可显式构造。
#[derive(Clone, Debug)]
pub struct AutoCompactConfig {
    /// `autoCompactEnabled` / `DISABLE_AUTO_COMPACT` 的判定结果。
    pub auto_enabled: bool,
    /// `DISABLE_COMPACT`：关闭全部压缩。
    pub disabled: bool,
    /// `CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE`，仅可下调。
    pub pct_override: Option<u32>,
    /// `CODEAGENT3_AUTO_COMPACT_WINDOW`，与真实窗口取 min。
    pub window_override: Option<u64>,
    /// `CODEAGENT3_BLOCKING_LIMIT_OVERRIDE`，绝对 token 值。
    pub blocking_limit_override: Option<u64>,
}

impl Default for AutoCompactConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AutoCompactConfig {
    /// 从进程环境读取配置。
    // TODO(design): GlobalConfig `autoCompactEnabled` / `autoCompactThrd` 待配置服务
    // 提供者接入；当前以进程级环境变量为开关与阈值来源。
    pub fn from_env() -> Self {
        Self {
            auto_enabled: !env_flag("DISABLE_AUTO_COMPACT"),
            disabled: env_flag("DISABLE_COMPACT"),
            pct_override: env_percent("CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE"),
            window_override: env_u64("CODEAGENT3_AUTO_COMPACT_WINDOW").filter(|value| *value > 0),
            blocking_limit_override: env_u64("CODEAGENT3_BLOCKING_LIMIT_OVERRIDE")
                .filter(|value| *value > 0),
        }
    }

    /// 按有效上下文窗口推导四档阈值；非正窗口返回全零。
    pub fn thresholds(&self, window: u64) -> Thresholds {
        if window == 0 {
            return Thresholds {
                auto_compact: 0,
                warning: 0,
                error: 0,
                blocking_limit: 0,
            };
        }
        let base_window = self
            .window_override
            .map_or(window, |override_window| window.min(override_window));
        let auto_compact = if self.auto_enabled {
            let default = base_window.saturating_sub(AUTOCOMPACT_BUFFER_TOKENS);
            match self.pct_override {
                Some(percent) => {
                    default.min(base_window.saturating_mul(u64::from(percent.min(100))) / 100)
                }
                None => default,
            }
        } else {
            base_window
        };
        Thresholds {
            auto_compact,
            warning: auto_compact.saturating_sub(WARNING_THRESHOLD_BUFFER_TOKENS),
            error: auto_compact.saturating_sub(ERROR_THRESHOLD_BUFFER_TOKENS),
            blocking_limit: self
                .blocking_limit_override
                .unwrap_or_else(|| base_window.saturating_sub(BLOCKING_BUFFER_TOKENS)),
        }
    }
}

/// 四档阈值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    pub auto_compact: u64,
    pub warning: u64,
    pub error: u64,
    pub blocking_limit: u64,
}

/// 按当前 token 用量计算四档告警状态；窗口不可用时返回安全值。
pub fn token_warning_state(
    token_usage: u64,
    window: u64,
    auto_enabled: bool,
    thresholds: Thresholds,
) -> TokenWarningState {
    if window == 0 {
        return TokenWarningState {
            percent_left: 0,
            is_above_warning_threshold: false,
            is_above_error_threshold: false,
            is_above_auto_compact_threshold: false,
            is_at_blocking_limit: false,
        };
    }
    let remaining = window.saturating_sub(token_usage);
    TokenWarningState {
        percent_left: remaining
            .saturating_mul(100)
            .checked_div(window)
            .unwrap_or(0) as u32,
        is_above_warning_threshold: token_usage >= thresholds.warning,
        is_above_error_threshold: token_usage >= thresholds.error,
        is_above_auto_compact_threshold: auto_enabled && token_usage >= thresholds.auto_compact,
        is_at_blocking_limit: token_usage >= thresholds.blocking_limit,
    }
}

/// 自动压缩是否达到触发条件；阈值非正时不触发。
pub fn should_auto_compact(token_usage: u64, auto_enabled: bool, thresholds: Thresholds) -> bool {
    auto_enabled && thresholds.auto_compact > 0 && token_usage >= thresholds.auto_compact
}

/// 递归守卫：压缩自身派生的轮次不得再次触发自动压缩。
pub fn recursion_guard(query_source: &QuerySource) -> bool {
    matches!(
        query_source.0.as_str(),
        "compact" | "session_memory" | "extract_memories"
    )
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// 百分比环境变量按浮点读取（`"65"`、`"65.0"` 都可），四舍五入后夹到 (0, 100]。
fn env_percent(name: &str) -> Option<u32> {
    let value = std::env::var(name).ok()?.trim().parse::<f64>().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value.min(100.0).round() as u32)
}
