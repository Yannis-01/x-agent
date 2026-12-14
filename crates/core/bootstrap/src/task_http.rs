//! 运行时任务的对内接口。
//!
//! 契约见 `core-openapi` 的 `v2/task`。`task.cancel` 按编号形态分流：会话请求
//! 编号中止会话，其余编号查任务注册表后终止。
//!
//! 子代理恢复的两条路由（候选查询与续跑）归 `agent_coordination` 插件
//! （`session.subagent_recovery_list` / `session.resumeSubagent`）：同一个路径被注册两次会让
//! 路由表冲突，因此这里只保留任务的三条。

use crate::models::{RequestIdentity, ServerState};
use crate::service::LocalAccess;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use core_wire::ErrorResponse;
use core_wire::requests::task::{TaskListQuery, TaskListQueryStatus};
use core_wire::responses::task::{TaskResource, TaskResourceStatus};
use identity_and_credentials_contracts::TokenScope;
use task_jobs_contracts::{JobId, JobKind, JobStatus, StopCause, StopResult};

pub(crate) const LIST_PATH: &str = "/api/v2/task";
pub(crate) const GET_PATH: &str = "/api/v2/task/{task_id}";
pub(crate) const CANCEL_PATH: &str = "/api/v2/task/{task_id}/cancel";

pub(crate) fn routes() -> Router<ServerState> {
    Router::new()
        .route(LIST_PATH, get(list))
        .route(GET_PATH, get(get_task))
        .route(CANCEL_PATH, post(cancel))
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
        Some(session_id) => jobs
            .registry()
            .list(&core_contracts::SessionId::new(session_id.clone())),
        None => jobs.registry().list_all(),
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
    let Some(view) = jobs.registry().get(&JobId::new(task_id)) else {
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
    if jobs.registry().get(&id).is_none() {
        return not_found();
    }
    match jobs.registry().stop(&id, StopCause::User) {
        Ok(StopResult::Requested | StopResult::AlreadyStopping) => {}
        Ok(StopResult::AlreadyTerminal(_)) => {}
        Err(error) => return problem(StatusCode::CONFLICT, "conflict", &error.to_string()),
    }
    let Some(view) = jobs.registry().get(&id) else {
        return not_found();
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(resource(view))).into_response()
}

/// 任务种类的对外词表。
///
/// **不是**内部 [`JobKind`] 的 `Debug` 输出：`Managed` 目前只由协同层产生（子代理与团队成员
/// 轮次），界面按 `agent` 识别这类任务，并在停止请求的回执上按同一个词核对身份；`Process` 是
/// 注册表启动的进程类任务。内部枚举改名或新增变体时，这里必须同步显式映射。
fn task_kind(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Managed => "agent",
        JobKind::Process => "process",
    }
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
        kind: task_kind(view.kind).to_owned(),
        status,
        session_id: Some(view.owner.as_str().to_owned()),
        prompt_id: None,
        title: Some(view.label),
        output_summary: view.summary,
        created_at: view.started_at.max(0).to_string(),
        updated_at: updated_at.to_string(),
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
