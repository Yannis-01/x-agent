//! 裁剪遥测：`context.history_prune.applied` / `.cycle_reset` 与估算失败留痕。
//!
//! 压力评估与「本轮未裁剪」每次请求都会发生，属于正常流程，不记日志；只有真的裁剪了、
//! 周期被重置或估算失败才留痕。
//!
//! NOTE(context-history-prune-telemetry)：事件总线 emit 不再等待——团队已定可观测统一由
//! `tracing` 承载，仓库的 observability 插件也只提供本地操作记录（operation facts）、没有面向
//! 插件的事件发布接口，这些遥测以 `tracing` 结构化字段落地即为最终形态，因此无需动作。若将来
//! 事件总线成为唯一遥测出口，回看此处把本模块的函数改成发布同名事件即可，调用点不变。

use context_management_contracts::context::context_history_prune::{
    CycleResetReason, CycleState, HistoryPruneResult, HistoryPruneStage, NoopReason,
};
use core_contracts::SessionId;

/// 本插件的日志 target。
pub const LOG_TARGET: &str = "codeagent_context_history_prune";

/// 已裁剪：档位、释放量、软/硬计数；投影只作用于本次请求，不落盘。
pub fn applied(session_id: &SessionId, result: &HistoryPruneResult) {
    agent_telemetry::event!(Info, "history_prune_projected", session_id = &session_id);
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
pub fn estimate_failed(session_id: &SessionId, error_type: &'static str) {
    agent_telemetry::event!(
        Warn,
        "history_prune_estimate_unavailable",
        session_id = &session_id
    );
    tracing::warn!(
        target: LOG_TARGET,
        event = "context.history_prune.noop",
        session_id = %session_id,
        reason = NoopReason::EstimateFailed.as_str(),
        "error.type" = error_type,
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
        agent_telemetry::event!(Info, "history_prune_cycle_reset", session_id = &session_id);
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
        agent_telemetry::event!(Debug, "history_prune_cycle_reset", session_id = &session_id);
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
