//! 裁剪遥测：`context.history_prune.evaluate` / `.noop` / `.applied` / `.cycle_reset`。
//!
//! NOTE(context-history-prune-telemetry)：事件总线 emit 不再等待——团队已定可观测统一由
//! `tracing` 承载，仓库的 observability 插件也只提供本地操作记录（operation facts）、没有面向
//! 插件的事件发布接口，四类遥测以 `tracing` 结构化字段落地即为最终形态，因此无需动作。若将来
//! 事件总线成为唯一遥测出口，回看此处把本模块的函数改成发布同名事件即可，调用点不变。

use context_management_contracts::context::context_history_prune::{
    CycleResetReason, CycleState, HistoryPruneResult, HistoryPruneStage, NoopReason, PruneDecision,
};
use core_contracts::SessionId;

use super::pressure::{PressureEstimate, PressureThresholds};

/// 本插件的日志 target。
pub const LOG_TARGET: &str = "codeagent_context_history_prune";

/// 评估事件：压力、预算、本轮决策与本周期生效档位。
pub fn evaluate(
    session_id: &SessionId,
    estimate: &PressureEstimate,
    thresholds: &PressureThresholds,
    cycle: CycleState,
    decision: PruneDecision,
    active: HistoryPruneStage,
) {
    tracing::debug!(
        target: LOG_TARGET,
        event = "context.history_prune.evaluate",
        session_id = %session_id,
        estimated_input_tokens = estimate.estimated_input_tokens,
        effective_input_budget = estimate.effective_input_budget,
        pressure = estimate.pressure,
        soft_threshold = thresholds.soft(),
        hard_threshold = thresholds.hard(),
        decision = decision_label(decision),
        active_stage = stage_label(active),
        soft_applied = cycle.soft_applied,
        hard_applied = cycle.hard_applied,
        "history_prune_evaluated"
    );
}

/// 未裁剪：原因与生效档位。
pub fn noop(session_id: &SessionId, reason: NoopReason, active: HistoryPruneStage) {
    tracing::debug!(
        target: LOG_TARGET,
        event = "context.history_prune.noop",
        session_id = %session_id,
        reason = reason.as_str(),
        active_stage = stage_label(active),
        "history_prune_skipped"
    );
}

/// 已裁剪：档位、释放量、软/硬计数；投影只作用于本次请求，不落盘。
pub fn applied(session_id: &SessionId, result: &HistoryPruneResult) {
    tracing::info!(
        target: LOG_TARGET,
        event = "context.history_prune.applied",
        session_id = %session_id,
        stage = stage_label(result.stage),
        estimated_tokens_freed = result.estimated_tokens_freed,
        soft_trimmed_results = result.soft_trimmed_results,
        hard_trimmed_results = result.hard_trimmed_results,
        projection_only = true,
        transcript_modified = false,
        "history_prune_projected"
    );
}

/// 估算不可用：安全降级，消息原样发送。
///
/// 错误文本来自计量服务，只放错误类别不放消息内容。
pub fn estimate_failed(session_id: &SessionId, error: &str) {
    tracing::warn!(
        target: LOG_TARGET,
        event = "context.history_prune.noop",
        session_id = %session_id,
        reason = NoopReason::EstimateFailed.as_str(),
        error = error,
        "history_prune_estimate_unavailable"
    );
}

/// 周期重置：重置前后状态与关联的压缩操作。
///
/// 压缩完成（含手动）为 info 级，其他触发源（会话重置 / 错误恢复 / 会话关闭）为 debug 级。
pub fn cycle_reset(
    session_id: &SessionId,
    reason: CycleResetReason,
    before: CycleState,
    after: CycleState,
    operation_id: Option<&str>,
) {
    let info_level = matches!(
        reason,
        CycleResetReason::CompactCompleted | CycleResetReason::ManualCompactCompleted
    );
    if info_level {
        tracing::info!(
            target: LOG_TARGET,
            event = "context.history_prune.cycle_reset",
            session_id = %session_id,
            reason = reason.as_str(),
            cycle_soft_before = before.soft_applied,
            cycle_hard_before = before.hard_applied,
            cycle_soft_after = after.soft_applied,
            cycle_hard_after = after.hard_applied,
            operation_id = operation_id.unwrap_or_default(),
            "history_prune_cycle_reset"
        );
    } else {
        tracing::debug!(
            target: LOG_TARGET,
            event = "context.history_prune.cycle_reset",
            session_id = %session_id,
            reason = reason.as_str(),
            cycle_soft_before = before.soft_applied,
            cycle_hard_before = before.hard_applied,
            cycle_soft_after = after.soft_applied,
            cycle_hard_after = after.hard_applied,
            operation_id = operation_id.unwrap_or_default(),
            "history_prune_cycle_reset"
        );
    }
}

fn stage_label(stage: HistoryPruneStage) -> &'static str {
    match stage {
        HistoryPruneStage::None => "none",
        HistoryPruneStage::Soft => "soft",
        HistoryPruneStage::Hard => "hard",
    }
}

fn decision_label(decision: PruneDecision) -> &'static str {
    match decision {
        PruneDecision::Noop(_) => "noop",
        PruneDecision::Soft => "soft",
        PruneDecision::Hard => "hard",
    }
}
