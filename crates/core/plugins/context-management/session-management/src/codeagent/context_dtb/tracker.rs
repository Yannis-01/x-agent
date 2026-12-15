//! 轮次计数与预算阈值状态机（TurnTracker）。
//!
//! 状态按会话 ID 隔离（子代理各有独立会话，天然互不干扰）；每次用户输入重置工具窗口，
//! 因此不需要从 transcript 恢复计数。预算窗口不额外落状态字段——「首窗口是否已激活储备」由
//! `tool_turns > initial_budget` 直接判定，因此 [`ConversationTurnState`] 只需要累计计数。
//!
//! 阈值表按优先级唯一命中，实现见 [`record_response_turn`]；默认配置（initial=25 / additional=100）
//! 代入后：中点 13、首窗口低位 5、储备中点 50、储备低位 20、储备临界 5、超预算间隔 20。

use std::collections::HashMap;
use std::sync::Mutex;

use context_management_contracts::context::context_dtb::{
    CheckpointPhase, ConversationTurnState, DynamicTurnConfig,
};

/// 按 conversationId 隔离的轮次状态表。
#[derive(Debug, Default)]
pub struct TurnTracker {
    /// 每个对话一份轮次状态；只增不删（对话结束时随进程代次一同回收）。
    states: Mutex<HashMap<String, ConversationTurnState>>,
}

impl TurnTracker {
    /// 建一张空状态表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 读-改-写一个对话的轮次状态。
    ///
    /// 状态表里没有会 panic 的临界区，锁中毒按「数据仍在」继续使用，避免一个对话的异常影响
    /// 其余对话的计数。
    pub fn with_state<R>(
        &self,
        conversation_id: &str,
        update: impl FnOnce(&mut ConversationTurnState) -> R,
    ) -> R {
        let mut states = self.lock();
        let state = states.entry(conversation_id.to_owned()).or_default();
        update(state)
    }

    /// 读一个对话的轮次状态快照（诊断与测试用）。
    pub fn snapshot(&self, conversation_id: &str) -> Option<ConversationTurnState> {
        self.lock().get(conversation_id).copied()
    }

    /// 会话结束：丢弃该会话的轮次状态。
    pub fn forget(&self, conversation_id: &str) {
        self.lock().remove(conversation_id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ConversationTurnState>> {
        self.states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 当前窗口预算：首窗口为 `initial_budget`，扩过之后为 `initial_budget + additional_budget`。
pub fn current_budget(state: &ConversationTurnState, config: &DynamicTurnConfig) -> u32 {
    if is_extended(state, config) {
        config
            .initial_budget
            .saturating_add(config.additional_budget)
    } else {
        config.initial_budget
    }
}

/// 当前窗口剩余轮次；已超出预算时为负数（超出的轮数）。
pub fn remaining_turns(state: &ConversationTurnState, config: &DynamicTurnConfig) -> i64 {
    i64::from(current_budget(state, config)) - i64::from(state.tool_turns)
}

/// 是否已激活储备：首窗口的工具轮次用尽（`tool_turns > initial_budget`）。
pub fn is_extended(state: &ConversationTurnState, config: &DynamicTurnConfig) -> bool {
    state.tool_turns > config.initial_budget
}

/// 记录一次响应的工具轮次并返回命中的 checkpoint。
///
/// 优先级（设计稿「阶段阈值表」，`turn-tracker.ts:76-216`）：
/// 1. `reserve_start`：首窗口耗尽（`remaining <= 0` 且未扩过）→ 激活储备；
/// 2. `exhausted`：`turns_over == 0`；
/// 3. `over_budget`：`turns_over % max(20, ceil(additional × 0.2)) == 0`；
/// 4. `pre_extension`：`remaining == 1`；
/// 5. `reserve_critical`：`remaining == min(5, max(1, ceil(additional × 0.05)))`；
/// 6. `reserve_low`：`remaining == max(2, ceil(additional × 0.2))`；
/// 7. `reserve_mid`：`remaining == max(1, ceil(additional × 0.5))`；
/// 8. `low`：`remaining == max(2, ceil(initial × 0.2))`；
/// 9. `midpoint`：`turns_used == max(1, ceil(initial × 0.5))`。
///
/// 第 5～7 条只在储备窗口判定、第 8～9 条只在首窗口判定：默认配置下 `low` 与
/// `reserve_critical` 的数值都是 5，只有按窗口分流两条阈值才都可达（源码以当前 base 计算
/// `remaining`，两个数值同源于不同 base）。
pub fn record_response_turn(
    state: &mut ConversationTurnState,
    config: &DynamicTurnConfig,
) -> Option<CheckpointPhase> {
    state.tool_turns = state.tool_turns.saturating_add(1);
    let phase = evaluate(state, config);
    if let Some(phase) = phase {
        state.last_reminder_phase = phase.code();
    }
    phase
}

/// 阈值状态机的纯判定（不修改状态；`state.tool_turns` 已包含本次轮次）。
fn evaluate(state: &ConversationTurnState, config: &DynamicTurnConfig) -> Option<CheckpointPhase> {
    let used = state.tool_turns;
    let extended = is_extended(state, config);
    let budget = current_budget(state, config);
    let remaining = i64::from(budget) - i64::from(used);
    // 超出的轮数用有符号数：预算内为负，不许按 0 处理（否则预算内的每一轮都会被当成
    // `exhausted`）。
    let turns_over = i64::from(used) - i64::from(budget);
    if !extended && remaining <= 0 {
        // 首窗口恰好用尽：激活储备（下一次判定开始按 initial + additional 计算）。
        return Some(CheckpointPhase::ReserveStart);
    }
    if extended {
        let over_budget_interval = over_budget_interval(config);
        let reserve_critical = reserve_critical_turns(config);
        let reserve_low = reserve_low_turns(config);
        let reserve_mid = reserve_mid_turns(config);
        if turns_over == 0 {
            return Some(CheckpointPhase::Exhausted);
        }
        if turns_over > 0 && turns_over % i64::from(over_budget_interval) == 0 {
            return Some(CheckpointPhase::OverBudget);
        }
        if remaining == 1 {
            return Some(CheckpointPhase::PreExtension);
        }
        if remaining == i64::from(reserve_critical) {
            return Some(CheckpointPhase::ReserveCritical);
        }
        if remaining == i64::from(reserve_low) {
            return Some(CheckpointPhase::ReserveLow);
        }
        if remaining == i64::from(reserve_mid) {
            return Some(CheckpointPhase::ReserveMid);
        }
        return None;
    }
    // 首窗口（尚未激活储备）。
    if remaining == 1 {
        return Some(CheckpointPhase::PreExtension);
    }
    if remaining == i64::from(low_turns(config)) {
        return Some(CheckpointPhase::Low);
    }
    if used == midpoint_turns(config) {
        return Some(CheckpointPhase::Midpoint);
    }
    None
}

/// 超预算提醒间隔：`max(20, ceil(additional × 0.2))`。
pub fn over_budget_interval(config: &DynamicTurnConfig) -> u32 {
    config.additional_budget.div_ceil(5_u32).max(20_u32)
}

/// 储备临界阈值：`min(5, max(1, ceil(additional × 0.05)))`。
pub fn reserve_critical_turns(config: &DynamicTurnConfig) -> u32 {
    config
        .additional_budget
        .div_ceil(20_u32)
        .clamp(1_u32, 5_u32)
}

/// 储备低位阈值：`max(2, ceil(additional × 0.2))`。
pub fn reserve_low_turns(config: &DynamicTurnConfig) -> u32 {
    config.additional_budget.div_ceil(5_u32).max(2_u32)
}

/// 储备中点阈值：`max(1, ceil(additional × 0.5))`。
pub fn reserve_mid_turns(config: &DynamicTurnConfig) -> u32 {
    config.additional_budget.div_ceil(2_u32).max(1_u32)
}

/// 首窗口低位阈值：`max(2, ceil(initial × 0.2))`。
pub fn low_turns(config: &DynamicTurnConfig) -> u32 {
    config.initial_budget.div_ceil(5_u32).max(2_u32)
}

/// 首窗口中点阈值：`max(1, ceil(initial × 0.5))`。
pub fn midpoint_turns(config: &DynamicTurnConfig) -> u32 {
    config.initial_budget.div_ceil(2_u32).max(1_u32)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/thresholds.rs"]
mod tests;
