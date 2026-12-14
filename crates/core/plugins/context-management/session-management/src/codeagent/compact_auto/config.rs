//! compact-auto 的配置来源、阈值推导与四档告警判定。
//!
//! 配置分两层：进程级环境变量（开关与覆写）和用户全局配置
//! （[`UserAutoCompactSettings`]：`autoCompactEnabled` / `autoCompactThrd`）。
//!
//! 阈值口径按设计：自动压缩阈值 = 有效上下文窗口 × 比例。比例优先取用户配置的
//! `autoCompactThrd`，未配置时取构建期比例 `ARGS_AUTOCOMPACT_PCT`（默认 90%）；环境覆写
//! 只能下调；比例夹在 [`ARGS_AUTOCOMPACT_PCT_MIN`] 与 [`ARGS_AUTOCOMPACT_PCT_MAX`] 之间。
//! 告警/错误阈值各再减 20000；阻塞上限默认取窗口减 3000，可被绝对 token 覆写。

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{ConfigRead, WorkspaceBinding};
use context_management_contracts::QuerySource;
use context_management_contracts::session_management::compact::TokenWarningState;
use std::path::Path;

/// 构建期自动压缩阈值比例 `ARGS_AUTOCOMPACT_PCT`（百分数）。
pub const ARGS_AUTOCOMPACT_PCT: u64 = 90;
/// 阈值比例的下限 `ARGS_AUTOCOMPACT_PCT_MIN`（百分数）。
pub const ARGS_AUTOCOMPACT_PCT_MIN: u64 = 50;
/// 阈值比例的上限 `ARGS_AUTOCOMPACT_PCT_MAX`（百分数）。
pub const ARGS_AUTOCOMPACT_PCT_MAX: u64 = 95;
/// 手动压缩的保留缓冲 `MANUAL_COMPACT_BUFFER_TOKENS`：自动压缩关闭时 `/context` 报告的缓冲。
pub const MANUAL_COMPACT_BUFFER_TOKENS: u64 = 3_000;
/// 告警阈值与自动压缩阈值之间的缓冲。
pub const WARNING_THRESHOLD_BUFFER_TOKENS: u64 = 20_000;
/// 错误阈值与自动压缩阈值之间的缓冲。
pub const ERROR_THRESHOLD_BUFFER_TOKENS: u64 = 20_000;
/// 阻塞上限与上下文窗口之间的保留缓冲。
pub const BLOCKING_BUFFER_TOKENS: u64 = 3_000;
/// 连续非 abort 失败达到该次数后，本会话跳过后续自动压缩。
pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// 设置项：是否启用自动压缩（缺省开启）。
pub const FIELD_AUTO_COMPACT_ENABLED: &str = "autoCompactEnabled";
/// 设置项：自动压缩阈值比例（0–1）。
pub const FIELD_AUTO_COMPACT_THRESHOLD: &str = "autoCompactThrd";

/// 读用户全局配置里的自动压缩设置：工作目录决定合并哪一份项目配置，全局用户配置总是参与。
/// 读不到工作区、不是工作区视图时返回 `None`，由调用方按进程级配置工作。
pub async fn read_user_settings(
    settings: &SettingsProvider,
    directory: &Path,
) -> Option<UserAutoCompactSettings> {
    let workspace = settings
        .bind_workspace(WorkspaceBinding {
            root: directory.to_path_buf(),
            directory: directory.to_path_buf(),
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .ok()?;
    let ConfigRead::Workspace(view) = settings.read_config(&workspace, None).await.ok()? else {
        return None;
    };
    let effective = serde_json::to_value(&view.effective).ok()?;
    Some(UserAutoCompactSettings::from_value(&effective))
}

/// 用户全局配置（GlobalConfig）里的自动压缩设置，位于用户设置文件的顶层。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UserAutoCompactSettings {
    /// `autoCompactEnabled`：未配置视为开启。
    pub enabled: Option<bool>,
    /// `autoCompactThrd`（0–1 比例）：未配置或无效时为 `None`。
    pub threshold_ratio: Option<f64>,
}

impl UserAutoCompactSettings {
    /// 从用户设置的 JSON 视图读取；无效的阈值比例（非数字或不在 (0, 1] 内）按未配置处理。
    pub fn from_value(view: &serde_json::Value) -> Self {
        let threshold_ratio = view
            .get("autoCompactThrd")
            .and_then(serde_json::Value::as_f64)
            .filter(|ratio| ratio.is_finite() && *ratio > 0.0 && *ratio <= 1.0);
        Self {
            enabled: view
                .get("autoCompactEnabled")
                .and_then(serde_json::Value::as_bool),
            threshold_ratio,
        }
    }
}

/// 自动压缩配置：环境变量按进程启动读取，测试可显式构造。
#[derive(Clone, Debug)]
pub struct AutoCompactConfig {
    /// `autoCompactEnabled` / `DISABLE_AUTO_COMPACT` 的判定结果。
    pub auto_enabled: bool,
    /// `DISABLE_COMPACT`：关闭全部压缩。
    pub disabled: bool,
    /// GlobalConfig `autoCompactThrd`（0–1 比例），阈值比例里优先级最高；未配置为 `None`。
    pub auto_compact_thrd: Option<f64>,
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
    pub fn from_env() -> Self {
        Self {
            auto_enabled: !env_flag("DISABLE_AUTO_COMPACT"),
            disabled: env_flag("DISABLE_COMPACT"),
            auto_compact_thrd: None,
            pct_override: env_percent("CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE"),
            window_override: env_u64("CODEAGENT3_AUTO_COMPACT_WINDOW").filter(|value| *value > 0),
            blocking_limit_override: env_u64("CODEAGENT3_BLOCKING_LIMIT_OVERRIDE")
                .filter(|value| *value > 0),
        }
    }

    /// 叠加用户全局配置：`autoCompactEnabled` 与进程级开关相与，`autoCompactThrd`
    /// 优先于已有的阈值比例。
    pub fn with_user(mut self, user: UserAutoCompactSettings) -> Self {
        self.auto_enabled &= user.enabled.unwrap_or(true);
        self.auto_compact_thrd = user.threshold_ratio.or(self.auto_compact_thrd);
        self
    }

    /// 阈值比例（百分数）：`autoCompactThrd` 优先，未配置时取构建期比例；环境覆写只能下调。
    fn threshold_percent(&self) -> u64 {
        let base = self
            .auto_compact_thrd
            .map_or(ARGS_AUTOCOMPACT_PCT, |ratio| {
                (ratio.clamp(0.0, 1.0) * 100.0).round() as u64
            });
        self.pct_override
            .map_or(base, |percent| base.min(u64::from(percent)))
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
            let percent = self
                .threshold_percent()
                .clamp(ARGS_AUTOCOMPACT_PCT_MIN, ARGS_AUTOCOMPACT_PCT_MAX);
            base_window.saturating_mul(percent) / 100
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

/// `/context` 报告的保留缓冲：自动压缩开启时是窗口与阈值之差，关闭时取手动压缩的缓冲。
pub fn autocompact_buffer(window: u64, auto_compact_threshold: Option<u64>) -> u64 {
    auto_compact_threshold.map_or(MANUAL_COMPACT_BUFFER_TOKENS, |threshold| {
        window.saturating_sub(threshold)
    })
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
    crate::env_access::ENVIRONMENT
        .var(name)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

fn env_u64(name: &str) -> Option<u64> {
    crate::env_access::ENVIRONMENT
        .var(name)
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// 百分比环境变量按浮点读取（`"65"`、`"65.0"` 都可），四舍五入后夹到 (0, 100]。
fn env_percent(name: &str) -> Option<u32> {
    let value = crate::env_access::ENVIRONMENT
        .var(name)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value.min(100.0).round() as u32)
}
