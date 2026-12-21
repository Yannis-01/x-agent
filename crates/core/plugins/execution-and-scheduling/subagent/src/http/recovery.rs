//! 两条子代理恢复路由：候选查询与批量恢复。
//!
//! 语义是**子代理语义**（设计 §7.7）：候选来自进程内派发台账的
//! [`Subagent::query_recovery_candidates`](subagent_contracts::subagent::Subagent::query_recovery_candidates)，恢复是
//! [`Subagent::batch_recover`](subagent_contracts::subagent::Subagent::batch_recover)——对每个被受理的标识走一次续命链路（逐个续跑），不是
//! "重建可读记录"。
//!
//! # 字段按 `core-wire`
//!
//! 候选是**裸数组**，元素字段用 `core-wire` 的 `RecoveryCandidate`（`agentId` / `apiError` /
//! `errorType` / `status` / `summary`）；恢复结果直接用 `core-wire` 的
//! `RecoveryPipelineResult`（`attempts` + `rejectedAgentIds`，每项是 `agentId` / `success` /
//! `error?`）。`apiError` 由失败类型推导：只有"没有发生模型请求"
//! （`no_response_requested`）不算 API 错误。恢复响应不含 `statusPayload`：契约类型里已经没有
//! 这个字段。

use agent_plugin_http::{ApiError, Json, Path};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Extension;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use core_contracts::{AgentId, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::session::{
    SessionResumeSubagentPath, SessionSubagentRecoveryListPath, SubagentRecoveryRequest,
};
use core_wire::responses::session as wire;
use subagent_contracts::subagent::{
    RecoveryCandidate, RecoveryCandidateErrorType, RecoveryCandidateStatus,
};

use super::{
    Generation, coordination_error, error_response, read_json, scoped_principal, unavailable,
    validation,
};

/// `session.subagent_recovery_list`：扫描父会话内的崩溃子代理候选。
///
/// 响应是**裸数组**；台账为空时返回空数组，不返回错误（进程重启后台账就是空的）。
pub async fn list_candidates(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<SessionSubagentRecoveryListPath>,
) -> Response {
    let Some(generation) = generation else {
        return error_response(unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let parent_session = SessionId::from(path.0.session_id);

    match generation
        .services()
        .subagent
        .query_recovery_candidates(&parent_session)
        .await
    {
        Ok(candidates) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(
                candidates
                    .into_iter()
                    .map(candidate)
                    .collect::<Vec<wire::RecoveryCandidate>>(),
            ),
        )
            .into_response(),
        Err(error) => recovery_failure(error),
    }
}

/// `session.resumeSubagent`：批量恢复一批子代理，逐个续跑。
///
/// 未被受理的标识（不属于这个父会话、已不是候选）原样回在 `rejectedAgentIds` 里，**不返回
/// 404**：调用方据此区分"没救"与"救了但失败"。
pub async fn resume(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    path: Path<SessionResumeSubagentPath>,
    body: Body,
) -> Response {
    let Some(generation) = generation else {
        return error_response(unavailable());
    };
    if let Err(error) = scoped_principal(principal) {
        return error_response(error);
    }
    let body = match read_json::<SubagentRecoveryRequest>(body).await {
        Ok(body) => body,
        Err(error) => return error_response(error),
    };
    // 空选择与空白标识是入参错误：批量恢复没有可做的动作，回一个空结果会掩盖调用方的 bug。
    if body.agent_ids.is_empty()
        || body
            .agent_ids
            .iter()
            .any(|agent_id| agent_id.trim().is_empty())
    {
        return error_response(validation(
            "agentIds must contain at least one non-empty identifier",
        ));
    }
    let parent_session = SessionId::from(path.0.session_id);
    let agent_ids: Vec<AgentId> = body.agent_ids.into_iter().map(AgentId::from).collect();

    match generation
        .services()
        .subagent
        .batch_recover(&parent_session, &agent_ids)
        .await
    {
        Ok(result) => Json(wire::RecoveryPipelineResult {
            attempts: result
                .attempts
                .into_iter()
                .map(|attempt| wire::RecoveryAttemptResult {
                    agent_id: attempt.agent_id.as_str().to_owned(),
                    success: attempt.success,
                    // 续跑不产出新的输出文件位置：报告的摘要与终态都在台账里。
                    output_file: None,
                    error: attempt.error.map(Some),
                })
                .collect(),
            // 已废弃字段：契约保留它只为兼容既有客户端，恢复响应不再携带状态载荷。
            #[allow(deprecated)]
            status_payload: None,
            rejected_agent_ids: result
                .rejected_agent_ids
                .into_iter()
                .map(|agent_id| agent_id.as_str().to_owned())
                .collect(),
        })
        .into_response(),
        Err(error) => recovery_failure(error),
    }
}

fn recovery_failure(error: subagent_contracts::SubagentError) -> Response {
    match error {
        subagent_contracts::SubagentError::SessionNotFound { .. } => {
            ApiError::not_found("session.subagent_recovery.not_found", "Session not found")
                .with_details(
                    [("cause".into(), error.code().into())]
                        .into_iter()
                        .collect(),
                )
                .into_response()
        }
        other => error_response(coordination_error(other)),
    }
}

/// 领域候选 → 传输候选；`apiError` 由失败类型推导（见模块文档）。
fn candidate(candidate: RecoveryCandidate) -> wire::RecoveryCandidate {
    let api_error = !matches!(
        candidate.error_type,
        RecoveryCandidateErrorType::NoResponseRequested
    );
    wire::RecoveryCandidate {
        agent_id: candidate.agent_id.as_str().to_owned(),
        api_error,
        error_type: match candidate.error_type {
            RecoveryCandidateErrorType::RateLimit => wire::RecoveryCandidateErrorType::RateLimit,
            RecoveryCandidateErrorType::ApiError => wire::RecoveryCandidateErrorType::ApiError,
            RecoveryCandidateErrorType::NoResponseRequested => {
                wire::RecoveryCandidateErrorType::NoResponseRequested
            }
            RecoveryCandidateErrorType::ProcessCrashed => {
                wire::RecoveryCandidateErrorType::ProcessCrashed
            }
        },
        status: match candidate.status {
            RecoveryCandidateStatus::RecommendedRetry => {
                wire::RecoveryCandidateStatus::RecommendedRetry
            }
            RecoveryCandidateStatus::ManualRetry => wire::RecoveryCandidateStatus::ManualRetry,
        },
        summary: candidate.summary,
    }
}
