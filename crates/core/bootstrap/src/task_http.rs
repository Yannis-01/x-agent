//! 运行时任务与子代理恢复的对内接口。
//!
//! 契约见 `core-openapi` 的 `v2/task`。`task.cancel` 按编号形态分流：会话请求
//! 编号中止会话，其余编号查任务注册表后终止。子代理恢复的两个接口由
//! `AgentCoordinationService` 提供数据：任务注册表只管后台任务，不承载子代理身份。

use crate::models::{RequestIdentity, ServerState};
use crate::service::LocalAccess;
use agent_coordination_contracts::AgentCoordinationService;
use agent_coordination_contracts::subagent::{
    RecoveryCandidate as DomainCandidate, RecoveryCandidateErrorType as DomainErrorType,
    RecoveryCandidateStatus as DomainStatus,
};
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
use task_jobs_contracts::{JobId, JobStatus, StopCause, StopResult};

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
    let jobs = jobs.registry();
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
    let jobs = jobs.registry();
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
    let jobs = jobs.registry();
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

/// 在当前代次解析 `AgentCoordinationService`；未装配或只读模式下为 `None`。
fn coordination(state: &ServerState) -> Option<cordis_rs::ServiceRef<AgentCoordinationService>> {
    state.task_context()?.get::<AgentCoordinationService>().ok()
}

/// `session.subagent_recovery_list`：列出父会话下可恢复的子代理候选。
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
    let Some(service) = coordination(&state) else {
        return unavailable();
    };
    let session = core_contracts::SessionId::new(session_id);
    let candidates = service
        .call_async(move |service, _| async move {
            service
                .subagent
                .query_recovery_candidates(&session)
                .await
                .map_err(|_| ())
        })
        .await;
    let Ok(Ok(candidates)) = candidates else {
        return unavailable();
    };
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

/// `session.resumeSubagent`：按用户选择续跑子代理。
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
    };
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        return invalid_query();
    };
    let Ok(request) = serde_json::from_slice::<SessionResumeSubagentBody>(&bytes) else {
        return invalid_query();
    };
    let Some(service) = coordination(&state) else {
        return unavailable();
    };
    let session = core_contracts::SessionId::new(session_id);
    let ids: Vec<core_contracts::AgentId> = request
        .agent_ids
        .iter()
        .map(|id| core_contracts::AgentId::new(id.clone()))
        .collect();
    // 恢复前先取候选：`statusPayload.resumeEntries` 需要每个子代理的失败类型，而批量恢复
    // 的结果只带成功与否。候选与恢复在同一次服务调用里完成，避免代次切换造成两者错位。
    let report = service
        .call_async(move |service, _| {
            let ids = ids.clone();
            async move {
                let candidates = service
                    .subagent
                    .query_recovery_candidates(&session)
                    .await
                    .map_err(|_| ())?;
                let report = service
                    .subagent
                    .batch_recover(&session, &ids)
                    .await
                    .map_err(|_| ())?;
                Ok::<_, ()>((candidates, report))
            }
        })
        .await;
    let Ok(Ok((candidates, report))) = report else {
        return unavailable();
    };
    let error_type = |agent_id: &str| {
        candidates
            .iter()
            .find(|candidate| candidate.agent_id.as_str() == agent_id)
            .map(|candidate| match candidate.error_type {
                DomainErrorType::RateLimit => RecoveryStatusEntryErrorType::RateLimit,
                DomainErrorType::ApiError => RecoveryStatusEntryErrorType::ApiError,
                DomainErrorType::NoResponseRequested => {
                    RecoveryStatusEntryErrorType::NoResponseRequested
                }
            })
            .unwrap_or(RecoveryStatusEntryErrorType::NoResponseRequested)
    };
    let attempts: Vec<RecoveryAttemptResult> = report
        .attempts
        .iter()
        .map(|attempt| RecoveryAttemptResult {
            agent_id: attempt.agent_id.to_string(),
            success: attempt.success,
            output_file: None,
            error: attempt.error.clone().map(Some),
        })
        .collect();
    let entries: Vec<RecoveryStatusEntry> = report
        .attempts
        .iter()
        .map(|attempt| RecoveryStatusEntry {
            agent_id: attempt.agent_id.to_string(),
            error_type: error_type(attempt.agent_id.as_str()),
            recovered: attempt.success,
            output_file: None,
            error: attempt.error.clone().map(Some),
        })
        .collect();
    let payload = (!entries.is_empty()).then_some(RecoveryStatusPayloadValue {
        kind: RecoveryStatusPayloadValueKind::SubagentRecoveryNotification,
        resume_entries: entries,
    });
    Json(RecoveryPipelineResult {
        attempts,
        status_payload: payload,
        rejected_agent_ids: report
            .rejected_agent_ids
            .iter()
            .map(|id| id.to_string())
            .collect(),
    })
    .into_response()
}

fn recovery_candidate(candidate: DomainCandidate) -> RecoveryCandidate {
    RecoveryCandidate {
        agent_id: candidate.agent_id.to_string(),
        api_error: matches!(candidate.error_type, DomainErrorType::ApiError),
        error_type: match candidate.error_type {
            DomainErrorType::RateLimit => RecoveryCandidateErrorType::RateLimit,
            DomainErrorType::ApiError => RecoveryCandidateErrorType::ApiError,
            DomainErrorType::NoResponseRequested => RecoveryCandidateErrorType::NoResponseRequested,
        },
        status: match candidate.status {
            DomainStatus::RecommendedRetry => RecoveryCandidateStatus::RecommendedRetry,
            DomainStatus::ManualRetry => RecoveryCandidateStatus::ManualRetry,
        },
        summary: candidate.summary,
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
