//! 文本调用重试预算。调用结果未确认时，不能把可能已消耗的用量重新发放。

use super::{CheckpointError, state::CheckpointTime};
use crate::codeagent_plugin_agent_runtime::agent_loop::{Budget, KernelLimits, KernelUsage};
use core_contracts::ErrorCategory;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextBudgetSnapshot {
    pub budget: Budget,
    usage: KernelUsage,
    timing: CheckpointTime,
    max_tokens: u64,
    max_cost_micros: u64,
    awaiting_usage: bool,
}

pub enum TextRetryBudget {
    Legacy(Budget),
    Recorded(TextBudgetSnapshot),
}

impl TextRetryBudget {
    /// 让派发前的可选检索沿用已记录的 Turn 时限和可用用量。
    pub fn dispatch_deadline(
        &self,
        mut limits: KernelLimits,
        deadline: Instant,
    ) -> Result<Instant, ErrorCategory> {
        let mut deadline = limits.turn_deadline(deadline);
        if let Self::Recorded(snapshot) = self {
            snapshot.restore(&mut limits, &mut deadline)?;
        }
        Ok(deadline)
    }
}

impl From<Budget> for TextRetryBudget {
    fn from(budget: Budget) -> Self {
        Self::Legacy(budget)
    }
}

impl TextBudgetSnapshot {
    pub(super) fn pending(
        budget: Budget,
        usage: KernelUsage,
        timing: Option<CheckpointTime>,
        limits: KernelLimits,
    ) -> Result<Self, ErrorCategory> {
        Ok(Self {
            budget,
            usage,
            timing: timing.ok_or(ErrorCategory::Conflict)?,
            max_tokens: limits.max_tokens,
            max_cost_micros: limits.max_cost_micros,
            awaiting_usage: true,
        })
    }

    pub(super) fn settled(mut self, usage: KernelUsage) -> Self {
        self.usage = usage;
        self.awaiting_usage = false;
        self
    }

    pub(super) fn restore(
        self,
        limits: &mut KernelLimits,
        deadline: &mut Instant,
    ) -> Result<(KernelUsage, CheckpointTime), ErrorCategory> {
        if self.awaiting_usage {
            return Err(ErrorCategory::ResourceExhausted);
        }
        if self.usage.cached_input_tokens > self.usage.input_tokens {
            return Err(ErrorCategory::Validation);
        }
        limits.max_tokens = limits.max_tokens.min(self.max_tokens);
        limits.max_cost_micros = limits.max_cost_micros.min(self.max_cost_micros);
        if self.usage.remaining_tokens(*limits) == 0
            || self.usage.cost_micros > u128::from(limits.max_cost_micros)
        {
            return Err(ErrorCategory::ResourceExhausted);
        }
        // 重启使用原绝对时限，当前更严格的 Profile 仍可缩短剩余时间。
        let saved =
            self.timing
                .restore(Duration::from_secs(1800))
                .map_err(|error| match error {
                    CheckpointError::Expired => ErrorCategory::Timeout,
                    _ => ErrorCategory::Conflict,
                })?;
        *deadline = (*deadline).min(saved);
        let timing = self
            .timing
            .restrict(*deadline)
            .ok_or(ErrorCategory::Conflict)?;
        Ok((self.usage, timing))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/agent_loop/execution/retry_budget/tests.rs"]
mod tests;
