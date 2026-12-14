//! 压力评估与档位判定。
//!
//! 估算口径经 `ContextTokenMeterApi`（由 Cordis 适配层注入）：消息级估算取会话消息，窗口取
//! 目标会话与模型的有效上下文窗口。本模块只做预算换算与阈值判定，不自己实现 token 计量。
//!
//! 预算公式（与设计一致）：`effectiveInputBudget = max(1, 窗口 − min(maxOutput, 24000))`，
//! `pressure = estimatedInputTokens / effectiveInputBudget`。

use context_management_contracts::context::ContextTokenMeterApi;
use context_management_contracts::context::context_history_prune::{
    CycleState, HistoryPruneStage, NoopReason, PruneDecision,
};
use context_management_contracts::session::Message;
use core_contracts::ModelRef;
use core_contracts::SessionId;

/// 输出预留上限：预算从上下文窗口里减去的输出 token 不超过该值。
pub const OUTPUT_RESERVE_LIMIT: u64 = 24_000;
/// 软档默认触发比例。
pub const DEFAULT_SOFT_TRIGGER_PCT: f64 = 0.4;
/// 硬档默认触发比例。
pub const DEFAULT_HARD_TRIGGER_PCT: f64 = 0.6;
/// 软档触发比例的配置键名（仅供配置注入方与测试使用；组件不直接读宿主环境）。
pub const ENV_SOFT_TRIGGER_PCT: &str = "HISTORY_PRUNE_SOFT_TRIGGER_PCT";
/// 硬档触发比例的配置键名（仅供配置注入方与测试使用；组件不直接读宿主环境）。
pub const ENV_HARD_TRIGGER_PCT: &str = "HISTORY_PRUNE_HARD_TRIGGER_PCT";

/// 单轮压力评估结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PressureEstimate {
    /// 估算的输入 token。
    pub estimated_input_tokens: u64,
    /// 有效输入预算 `max(1, 窗口 − min(maxOutput, 24000))`。
    pub effective_input_budget: u64,
    /// `estimated_input_tokens / effective_input_budget`。
    pub pressure: f64,
}

/// 软/硬档触发阈值，可经环境变量覆写。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PressureThresholds {
    soft: f64,
    hard: f64,
}

impl Default for PressureThresholds {
    fn default() -> Self {
        Self {
            soft: DEFAULT_SOFT_TRIGGER_PCT,
            hard: DEFAULT_HARD_TRIGGER_PCT,
        }
    }
}

impl PressureThresholds {
    /// 从本组件声明的环境项读取阈值；未声明或取值不合法时回退默认值。
    ///
    /// 生产路径只有这一个入口：`HISTORY_PRUNE_SOFT_TRIGGER_PCT` 与
    /// `HISTORY_PRUNE_HARD_TRIGGER_PCT` 在 [`crate::env_access`] 里登记，由环境服务提供取值。
    pub fn from_environment() -> Self {
        Self::from_lookup(|name| crate::env_access::ENVIRONMENT.var(name).ok())
    }

    /// 用给定阈值构造；越界值回退对应默认值（`(0, 1)` 开区间，非有限值同样回退）。
    pub fn new(soft: f64, hard: f64) -> Self {
        Self {
            soft: sanitize(soft, DEFAULT_SOFT_TRIGGER_PCT),
            hard: sanitize(hard, DEFAULT_HARD_TRIGGER_PCT),
        }
    }

    /// 从自定义查询函数读取，供单测替换环境变量来源。
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::new(
            parse_threshold(
                lookup(ENV_SOFT_TRIGGER_PCT).as_deref(),
                DEFAULT_SOFT_TRIGGER_PCT,
            ),
            parse_threshold(
                lookup(ENV_HARD_TRIGGER_PCT).as_deref(),
                DEFAULT_HARD_TRIGGER_PCT,
            ),
        )
    }

    /// 软档阈值。
    pub fn soft(self) -> f64 {
        self.soft
    }

    /// 硬档阈值。
    pub fn hard(self) -> f64 {
        self.hard
    }
}

/// 解析一个阈值覆写；`None`、非数字、非有限值或越界时回退 `fallback`。
pub fn parse_threshold(raw: Option<&str>, fallback: f64) -> f64 {
    let Some(raw) = raw else {
        return fallback;
    };
    match raw.trim().parse::<f64>() {
        Ok(value) => sanitize(value, fallback),
        Err(_) => fallback,
    }
}

/// 把阈值收敛到 `(0, 1)` 开区间；非法值回退 `fallback`。
fn sanitize(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0_f64 && value < 1.0_f64 {
        value
    } else {
        fallback
    }
}

/// 有效输入预算：窗口减去输出预留，至少为 1。
pub fn effective_input_budget(context_window: u64, max_output: u64) -> u64 {
    context_window
        .saturating_sub(max_output.min(OUTPUT_RESERVE_LIMIT))
        .max(1_u64)
}

/// 评估本会话当前的上下文压力。
///
/// # 参数
/// - `meter`：计量服务业务接口。
/// - `session_id`：目标会话 ID，用于读取有效窗口。
/// - `model`：本次请求的模型，用于选择计量口径。
/// - `messages`：当前消息视图。
///
/// # 返回值
/// 压力估算；计量链路失败时返回错误文本，由调用方安全降级。
pub fn calculate_history_prune_pressure(
    meter: &dyn ContextTokenMeterApi,
    session_id: &SessionId,
    model: &ModelRef,
    messages: &[Message],
) -> Result<PressureEstimate, String> {
    let estimated_input_tokens = meter
        .estimate_messages(messages, model)
        .map_err(|error| format!("{error:?}"))?;
    let limits = meter
        .get_effective_context_window_size(session_id, model)
        .map_err(|error| format!("{error:?}"))?;
    let effective_input_budget = effective_input_budget(limits.context_window, limits.max_output);
    Ok(PressureEstimate {
        estimated_input_tokens,
        effective_input_budget,
        pressure: estimated_input_tokens as f64 / effective_input_budget as f64,
    })
}

/// 本轮档位决策：达到硬档取硬档，达到软档取软档，否则 `Noop(BelowThreshold)`。
pub fn decide_history_prune_stages(
    pressure: f64,
    thresholds: &PressureThresholds,
) -> PruneDecision {
    if !pressure.is_finite() {
        return PruneDecision::Noop(NoopReason::BelowThreshold);
    }
    if pressure >= thresholds.hard() {
        PruneDecision::Hard
    } else if pressure >= thresholds.soft() {
        PruneDecision::Soft
    } else {
        PruneDecision::Noop(NoopReason::BelowThreshold)
    }
}

/// 本周期生效档位：本轮决策与本周期已应用档位取较大者（粘性，只升不降）。
pub fn active_stage(decision: PruneDecision, cycle: CycleState) -> HistoryPruneStage {
    decision.stage().max(cycle.applied_stage())
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_history_prune/pressure.rs"]
mod tests;
