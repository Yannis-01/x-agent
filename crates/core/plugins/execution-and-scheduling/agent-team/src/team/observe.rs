//! 团队固定观测句子与字段。
//!
//! 计划审批与失联两类调用点随对应链路落地；在链路合并前保留工具函数，避免两套句子漂移。
#![allow(dead_code)]
//!
//! 六类路径只使用这里的小工具函数，调用点不再各自拼 tracing 字段；正文是固定句子，变化的值
//! 放在属性里。属性不包含路径、提示词、工具入参/输出或模型响应。

use agent_team_contracts::team::MemberPhase;

/// 创建团队结束。
pub(crate) fn creation_finished(
    team_name: &str,
    outcome: &'static str,
    duration_ms: u64,
    member_count: usize,
) {
    agent_telemetry::event!(Info, "team creation finished");
    tracing::info!(
        target: crate::LOG_TARGET,
        team_name,
        outcome,
        duration_ms,
        member_count,
        "team creation finished"
    );
}

/// 成员轮次登记。
pub(crate) fn round_registered(
    team_name: &str,
    member_name: &str,
    outcome: &'static str,
    duration_ms: u64,
    error_code: Option<&str>,
) {
    agent_telemetry::event!(Info, "member round registered");
    tracing::info!(
        target: crate::LOG_TARGET,
        team_name,
        member_name,
        outcome,
        duration_ms,
        error_code,
        "member round registered"
    );
}

/// 一次审批等待结束。
pub(crate) fn approval_wait_finished(
    team_name: &str,
    member_name: &str,
    kind: &'static str,
    outcome: &'static str,
    duration_ms: u64,
) {
    agent_telemetry::event!(Info, "approval wait finished");
    tracing::info!(
        target: crate::LOG_TARGET,
        team_name,
        member_name,
        kind,
        outcome,
        duration_ms,
        "approval wait finished"
    );
}

/// 成员被判失联。
pub(crate) fn member_declared_lost(
    team_name: &str,
    member_name: &str,
    phase: MemberPhase,
    idle_ms: Option<u64>,
) {
    agent_telemetry::event!(Warn, "member declared lost");
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name,
        member_name,
        phase = ?phase,
        idle_ms,
        "member declared lost"
    );
}

/// 团队回收结束。
pub(crate) fn recovery_finished(
    team_name: Option<&str>,
    outcome: &'static str,
    duration_ms: u64,
    orphan_count: usize,
) {
    agent_telemetry::event!(Info, "team recovery finished");
    tracing::info!(
        target: crate::LOG_TARGET,
        team_name,
        outcome,
        duration_ms,
        orphan_count,
        "team recovery finished"
    );
}

/// 团队存储操作失败。
pub(crate) fn storage_operation_failed(operation: &'static str, error_code: &str) {
    agent_telemetry::event!(Warn, "team storage operation failed");
    tracing::warn!(
        target: crate::LOG_TARGET,
        operation,
        error_code,
        "team storage operation failed"
    );
}
