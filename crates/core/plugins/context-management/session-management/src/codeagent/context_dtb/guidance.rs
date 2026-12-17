//! 预算指引文案（system-reminder 包裹）。
//!
//! 四类产出：SessionStart 的会话启动指引、UserPromptSubmit 的完整初始策略、各 checkpoint 的
//! 阶段提醒、以及 SubagentStart 的合并串（SessionStart + UserPromptSubmit）。文案里的
//! `{initial}` / `{additional}` / `{budget}` / `{turns}` / `{remaining}` 是数值占位，全部由
//! [`DynamicTurnConfig`] 与 [`ConversationTurnState`] 代入，避免文案与预算配置漂移。

use context_management_contracts::context::context_dtb::{
    CheckpointPhase, ConversationTurnState, DynamicTurnConfig,
};

use super::tracker::current_budget;

/// SessionStart 注入模板（新会话声明预算；resume 分支不注入）。
pub const SESSION_START_GUIDANCE_TEMPLATE: &str = "<system-reminder>\nDynamic tool budget is enabled for this conversation: {initial} tool-call turns per user message, extendable by {additional} reserve turns (current total {budget}). The reserve may grow for complex task. Prefer batching independent calls and avoid redundant retries; budget reminders arrive before the budget runs out.\n</system-reminder>";

/// UserPromptSubmit 注入模板（完整初始策略；阶段提醒在 PostToolUse）。
pub const INITIAL_GUIDANCE_TEMPLATE: &str = "<system-reminder>\nBudget policy for this user message: first window {initial} tool-call turns, reserve {additional} turns, current total budget {budget}. The reserve may grow for complex task. Plan multi-step work so independent tool calls share one wave (a wave is counted once), and keep each call purposeful.\n</system-reminder>";

/// `reserve_start`：首窗口耗尽、储备已激活。
pub const RESERVE_START_TEMPLATE: &str = "<system-reminder>\nTool budget: the first window is used up ({turns} of {budget} tool-call turns). The {additional}-turn reserve is now active; {remaining} turns remain. Keep tool calls focused.\n</system-reminder>";

/// `exhausted`：名义预算恰好用尽。
pub const EXHAUSTED_TEMPLATE: &str = "<system-reminder>\nTool budget exhausted: {turns} tool-call turns against a budget of {budget}. Stop expanding scope and finish with the work already gathered.\n</system-reminder>";

/// `over_budget`：超预算周期提醒。
pub const OVER_BUDGET_TEMPLATE: &str = "<system-reminder>\nTool budget exceeded: {turns} tool-call turns against a budget of {budget} ({turns} is {over} turns over). Wrap up the task with the fewest remaining calls.\n</system-reminder>";

/// `pre_extension`：只剩 1 轮。
pub const PRE_EXTENSION_TEMPLATE: &str = "<system-reminder>\nTool budget: 1 tool-call turn left of {budget} ({turns} used). Use the next call for the most valuable remaining step.\n</system-reminder>";

/// `reserve_critical`：储备临界。
pub const RESERVE_CRITICAL_TEMPLATE: &str = "<system-reminder>\nTool budget critical: only {remaining} of {budget} tool-call turns remain (reserve window, {turns} used). Finish the task now.\n</system-reminder>";

/// `reserve_low`：储备低位。
pub const RESERVE_LOW_TEMPLATE: &str = "<system-reminder>\nTool budget low: {remaining} of {budget} tool-call turns remain ({turns} used). Prefer one decisive call over exploration.\n</system-reminder>";

/// `reserve_mid`：储备中点。
pub const RESERVE_MID_TEMPLATE: &str = "<system-reminder>\nTool budget at the reserve midpoint: {remaining} of {budget} tool-call turns remain ({turns} used). Consolidate what you have before adding calls.\n</system-reminder>";

/// `low`：首窗口低位。
pub const LOW_TEMPLATE: &str = "<system-reminder>\nTool budget low for this message: {remaining} of {budget} first-window turns remain ({turns} used). The {additional}-turn reserve activates only after the first window is spent.\n</system-reminder>";

/// `midpoint`：首窗口中点。
pub const MIDPOINT_TEMPLATE: &str = "<system-reminder>\nTool budget at the first-window midpoint: {turns} of {budget} tool-call turns used. Keep the remaining calls aimed at the deliverable.\n</system-reminder>";

/// 按 checkpoint 取提醒模板。
pub fn checkpoint_template(phase: CheckpointPhase) -> &'static str {
    match phase {
        CheckpointPhase::ReserveStart => RESERVE_START_TEMPLATE,
        CheckpointPhase::Exhausted => EXHAUSTED_TEMPLATE,
        CheckpointPhase::OverBudget => OVER_BUDGET_TEMPLATE,
        CheckpointPhase::PreExtension => PRE_EXTENSION_TEMPLATE,
        CheckpointPhase::ReserveCritical => RESERVE_CRITICAL_TEMPLATE,
        CheckpointPhase::ReserveLow => RESERVE_LOW_TEMPLATE,
        CheckpointPhase::ReserveMid => RESERVE_MID_TEMPLATE,
        CheckpointPhase::Low => LOW_TEMPLATE,
        CheckpointPhase::Midpoint => MIDPOINT_TEMPLATE,
    }
}

/// 会话启动指引（SessionStart 新会话分支）。
pub fn format_session_start_guidance(config: &DynamicTurnConfig) -> String {
    render(
        SESSION_START_GUIDANCE_TEMPLATE,
        &[
            ("{initial}", config.initial_budget.to_string()),
            ("{additional}", config.additional_budget.to_string()),
            (
                "{budget}",
                config
                    .initial_budget
                    .saturating_add(config.additional_budget)
                    .to_string(),
            ),
        ],
    )
}

/// 完整初始策略（UserPromptSubmit 注入；阶段提醒在 PostToolUse）。
pub fn format_initial_guidance(config: &DynamicTurnConfig) -> String {
    render(
        INITIAL_GUIDANCE_TEMPLATE,
        &[
            ("{initial}", config.initial_budget.to_string()),
            ("{additional}", config.additional_budget.to_string()),
            (
                "{budget}",
                config
                    .initial_budget
                    .saturating_add(config.additional_budget)
                    .to_string(),
            ),
        ],
    )
}

/// 子代理启动的合并注入串：SessionStart + UserPromptSubmit（等价两者先后注入）。
pub fn format_subagent_start_guidance(config: &DynamicTurnConfig) -> String {
    let mut guidance = format_session_start_guidance(config);
    guidance.push('\n');
    guidance.push_str(&format_initial_guidance(config));
    guidance
}

/// 阶段提醒（PostToolUse 命中 checkpoint 时注入）。
pub fn format_checkpoint_guidance(
    phase: CheckpointPhase,
    state: &ConversationTurnState,
    config: &DynamicTurnConfig,
) -> String {
    // reserve_start 这一轮正处在「首窗口用尽、储备刚激活」的时刻：状态里的窗口仍是首窗口，
    // 但提醒要说明激活后的预算（initial + additional）。
    let budget = if phase == CheckpointPhase::ReserveStart {
        config
            .initial_budget
            .saturating_add(config.additional_budget)
    } else {
        current_budget(state, config)
    };
    let remaining = (i64::from(budget) - i64::from(state.tool_turns)).max(0);
    // 未超预算时 `saturating_sub` 结果为 0，因此可以直接代入模板。
    let over_turns = state.tool_turns.saturating_sub(budget);
    render(
        checkpoint_template(phase),
        &[
            ("{turns}", state.tool_turns.to_string()),
            ("{budget}", budget.to_string()),
            ("{remaining}", remaining.to_string()),
            ("{initial}", config.initial_budget.to_string()),
            ("{additional}", config.additional_budget.to_string()),
            ("{over}", over_turns.to_string()),
        ],
    )
}

/// 逐项替换占位符；模板里没有的占位符保持原样（便于测试发现文案漏项）。
fn render(template: &str, values: &[(&str, String)]) -> String {
    let mut rendered = template.to_owned();
    for (placeholder, value) in values {
        rendered = rendered.replace(placeholder, value);
    }
    rendered
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/guidance.rs"]
mod tests;
