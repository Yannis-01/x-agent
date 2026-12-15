//! 在阶段完成时，用截至本轮的平均消耗估算剩余工具波次。最终的纯文本回复不消耗工具预算。

use context_management_contracts::context::context_dtb::DynamicTurnConfig;

/// 先乘后除，避免过早截断平均轮数。返回值必须能用 DTB 的 u32 总预算表示。
pub(super) fn projected_total(used: u32, completed: u32, remaining: u32) -> Option<u32> {
    let future = (u64::from(used) * u64::from(remaining)).checked_div(u64::from(completed))?;
    used.checked_add(u32::try_from(future).ok()?)
}

/// 每次用配置中的储备作下限，后续估算可以修正此前的高估。
pub(super) fn reserve(config: &DynamicTurnConfig, total: u32) -> u32 {
    config
        .additional_budget
        .max(total.saturating_sub(config.initial_budget))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/estimate.rs"]
mod tests;
