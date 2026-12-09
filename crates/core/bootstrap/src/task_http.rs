//! 运行时任务与子代理恢复的对内接口。
//!
//! 契约见 `core-openapi` 的 `v2/task`。`task.cancel` 按编号形态分流：会话请求
//! 编号中止会话，其余编号查任务注册表后终止。

use crate::models::{RequestIdentity, ServerState};
use crate::service::LocalAccess;
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use core_wire::ErrorResponse;
use core_wire::requests::session::{
    SessionResumeSubagentBody, SessionResumeSubagentQuery, SessionSubagentRecoveryListQuery,
};
use core_wire::requests::task::{TaskListQuery, TaskListQueryStatus};
use core_wire::responses::session::{
    RecoveryAttemptResult, RecoveryCandidate, RecoveryCandidateErrorType, RecoveryCandidateStatus,
    RecoveryPipelineResult, RecoveryStatusEntry, RecoveryStatusEntryErrorType,
    RecoveryStatusPayloadValue, RecoveryStatusPayloadValueKind,
};
use core_wire::responses::task::{TaskResource, TaskResourceStatus};
use identity_and_credentials_contracts::TokenScope;
use task_jobs_contracts::RecoveryErrorType;
use task_jobs_contracts::{JobId, JobStatus, StopCause, StopResult, TaskJobs};

pub(crate) const LIST_PATH: &str = "/api/v2/task";
pub(crate) const GET_PATH: &str = "/api/v2/task/{task_id}";
pub(crate) const CANCEL_PATH: &str = "/api/v2/task/{task_id}/cancel";
pub(crate) const RECOVERY_LIST_PATH: &str =
    "/api/v2/session/{session_id}/subagent-recovery/candidates";
pub(crate) const RECOVERY_RESUME_PATH: &str = "/api/v2/session/{session_id}/subagent-recovery";

pub(crate) fn routes() -> Router<ServerState> {
    Router::new()
        .route(LIST_PATH, get(list))
        .route(GET_PATH, get(get_task))
        .route(CANCEL_PATH, post(cancel))
        .route(RECOVERY_LIST_PATH, get(recovery_candidates))
        .route(RECOVERY_RESUME_PATH, post(resume_subagents))
}

async fn list(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    query: Result<Query<TaskListQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return invalid_query();
    };
    if identify(&state, &headers, access.as_ref(), TokenScope::Read).is_none() {
        return unauthorized();
    }
    let Some(jobs) = state.task_jobs() else {
        return unavailable();
    };
    let mut resources: Vec<TaskResource> = Vec::new();
    let views = match &query.session_id {
        Some(session_id) => jobs.list(&core_contracts::SessionId::new(session_id.clone())),
        None => jobs.list_all(),
    };
    resources.extend(views.into_iter().map(resource));
    if let Some(status) = query.status {
        let expected = wire_status(status);
        resources.retain(|item| item.status == expected);
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(resources)).into_response()
}

async fn get_task(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
) -> Response {
    if identify(&state, &headers, access.as_ref(), TokenScope::Read).is_none() {
        return unauthorized();
    }
    let Some(jobs) = state.task_jobs() else {
        return unavailable();
    };
    let Some(view) = jobs.get(&JobId::new(task_id)) else {
        return not_found();
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(resource(view))).into_response()
}

async fn cancel(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(task_id): Path<String>,
) -> Response {
    if identify(&state, &headers, access.as_ref(), TokenScope::Write).is_none() {
        return unauthorized();
    }
    let Some(jobs) = state.task_jobs() else {
        return unavailable();
    };
    let id = JobId::new(task_id);
    if jobs.get(&id).is_none() {
        return not_found();
    }
    match jobs.stop(&id, StopCause::User) {
        Ok(StopResult::Requested | StopResult::AlreadyStopping) => {}
        Ok(StopResult::AlreadyTerminal(_)) => {}
        Err(error) => return problem(StatusCode::CONFLICT, "conflict", &error.to_string()),
    }
    let Some(view) = jobs.get(&id) else {
        return not_found();
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(resource(view))).into_response()
}

fn resource(view: task_jobs_contracts::JobView) -> TaskResource {
    let status = match view.status {
        JobStatus::Completed => TaskResourceStatus::Completed,
        JobStatus::Failed => TaskResourceStatus::Failed,
        JobStatus::Terminated => TaskResourceStatus::Cancelled,
        _ => TaskResourceStatus::Running,
    };
    let updated_at = view.finished_at.unwrap_or(view.started_at).max(0) as u64;
    TaskResource {
        id: view.id.as_str().to_owned(),
        kind: format!("{:?}", view.kind).to_lowercase(),
        status,
        session_id: Some(view.owner.as_str().to_owned()),
        prompt_id: None,
        title: Some(view.label),
        output_summary: view.summary,
        created_at: view.started_at.max(0).to_string(),
        updated_at: updated_at.to_string(),
    }
}

/// `session.subagent_recovery_list`：扫描会话内的崩溃子代理候选。
async fn recovery_candidates(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    query: Result<
        Query<SessionSubagentRecoveryListQuery>,
        axum::extract::rejection::QueryRejection,
    >,
) -> Response {
    let Ok(Query(_query)) = query else {
        return invalid_query();
    };
    if identify(&state, &headers, access.as_ref(), TokenScope::Read).is_none() {
        return unauthorized();
    }
    let Some(jobs) = state.task_jobs() else {
        return unavailable();
    };
    let candidates = jobs.list_recovery_candidates(&core_contracts::SessionId::new(session_id));
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            candidates
                .into_iter()
                .map(recovery_candidate)
                .collect::<Vec<_>>(),
        ),
    )
        .into_response()
}

/// `session.resumeSubagent`：按用户选择重建可读记录；不重跑任务。
async fn resume_subagents(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    query: Result<Query<SessionResumeSubagentQuery>, axum::extract::rejection::QueryRejection>,
    body: Body,
) -> Response {
    let Ok(Query(_query)) = query else {
        return invalid_query();
    };
    if identify(&state, &headers, access.as_ref(), TokenScope::Write).is_none() {
        return unauthorized();
    }
    let Some(jobs) = state.task_jobs() else {
        return unavailable();
    };
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        return invalid_query();
    };
    let Ok(request) = serde_json::from_slice::<SessionResumeSubagentBody>(&bytes) else {
        return invalid_query();
    };
    let report = jobs
        .execute_recovery(
            &core_contracts::SessionId::new(session_id),
            request
                .agent_ids
                .iter()
                .map(task_jobs_contracts::JobId::new)
                .collect(),
        )
        .unwrap_or_default();
    let entries: Vec<RecoveryStatusEntry> = report
        .attempts
        .iter()
        .map(|attempt| RecoveryStatusEntry {
            agent_id: attempt.agent_id.clone(),
            error_type: recovery_entry_error_type(attempt.error_type),
            recovered: attempt.recovered,
            output_file: attempt
                .output_file
                .as_ref()
                .map(|path| Some(path.to_string_lossy().into_owned())),
            error: attempt.error.clone().map(Some),
        })
        .collect();
    let attempts: Vec<RecoveryAttemptResult> = report
        .attempts
        .iter()
        .map(|attempt| RecoveryAttemptResult {
            agent_id: attempt.agent_id.clone(),
            success: attempt.recovered,
            output_file: attempt
                .output_file
                .as_ref()
                .map(|path| Some(path.to_string_lossy().into_owned())),
            error: attempt.error.clone().map(Some),
        })
        .collect();
    let payload = (!entries.is_empty()).then(|| RecoveryStatusPayloadValue {
        kind: RecoveryStatusPayloadValueKind::SubagentRecoveryNotification,
        resume_entries: entries,
    });
    Json(RecoveryPipelineResult {
        attempts,
        status_payload: payload,
        rejected_agent_ids: report.rejected,
    })
    .into_response()
}

fn recovery_candidate(candidate: task_jobs_contracts::RecoveryCandidate) -> RecoveryCandidate {
    RecoveryCandidate {
        agent_id: candidate.agent_id,
        api_error: candidate.api_error,
        error_type: match candidate.error_type {
            RecoveryErrorType::RateLimit => RecoveryCandidateErrorType::RateLimit,
            RecoveryErrorType::ApiError => RecoveryCandidateErrorType::ApiError,
            RecoveryErrorType::ProcessCrashed => RecoveryCandidateErrorType::ProcessCrashed,
            RecoveryErrorType::NoResponseRequested => {
                RecoveryCandidateErrorType::NoResponseRequested
            }
        },
        status: if candidate.recommended {
            RecoveryCandidateStatus::RecommendedRetry
        } else {
            RecoveryCandidateStatus::ManualRetry
        },
        summary: candidate.summary,
    }
}

fn recovery_entry_error_type(error_type: RecoveryErrorType) -> RecoveryStatusEntryErrorType {
    match error_type {
        RecoveryErrorType::RateLimit => RecoveryStatusEntryErrorType::RateLimit,
        RecoveryErrorType::ApiError => RecoveryStatusEntryErrorType::ApiError,
        RecoveryErrorType::ProcessCrashed => RecoveryStatusEntryErrorType::ProcessCrashed,
        RecoveryErrorType::NoResponseRequested => RecoveryStatusEntryErrorType::NoResponseRequested,
    }
}

fn wire_status(status: TaskListQueryStatus) -> TaskResourceStatus {
    match status {
        TaskListQueryStatus::Pending => TaskResourceStatus::Pending,
        TaskListQueryStatus::Running => TaskResourceStatus::Running,
        TaskListQueryStatus::Completed => TaskResourceStatus::Completed,
        TaskListQueryStatus::Failed => TaskResourceStatus::Failed,
        TaskListQueryStatus::Cancelled => TaskResourceStatus::Cancelled,
    }
}

fn identify(
    state: &ServerState,
    headers: &HeaderMap,
    access: Option<&Extension<LocalAccess>>,
    scope: TokenScope,
) -> Option<RequestIdentity> {
    let identity = state.identify(headers, scope)?;
    match identity {
        RequestIdentity::Launcher => Some(RequestIdentity::Launcher),
        RequestIdentity::Device { .. } if access.is_some() => Some(identity),
        _ => None,
    }
}

fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}

fn invalid_query() -> Response {
    problem(StatusCode::BAD_REQUEST, "validation", "invalid task query")
}

fn unauthorized() -> Response {
    problem(
        StatusCode::UNAUTHORIZED,
        "permission_denied",
        "Bearer token required",
    )
}

fn unavailable() -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "task registry is unavailable",
    )
}

fn not_found() -> Response {
    problem(StatusCode::NOT_FOUND, "task.not_found", "task not found")
}
