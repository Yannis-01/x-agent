//! 运行时任务接口的 HTTP 边界，与 `core-openapi` 的 `v2/task` 契约对齐：
//!
//! GET    /api/v2/task                        任务列表（`task.list`）
//! GET    /api/v2/task/{task_id}              任务详情（`task.get`）
//! POST   /api/v2/task/{task_id}/cancel       取消任务（`task.cancel`）
//!
//! 令牌与作用域由宿主访问中间件统一校验：GET 要求 read，POST 要求 write。处理器
//! 只读取请求扩展里的 `RequestPrincipal`，不重复校验令牌。任务注册表随本插件同代次
//! 发布，路由只在注册表存在时登记；处理器仍保留注册表缺席时的 503 响应。

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    Json,
    extract::{Extension, Path, Query},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use core_wire::requests::task::{TaskListQuery, TaskListQueryStatus};
use core_wire::responses::task::{TaskResource, TaskResourceStatus};
use std::io;
use task_jobs_contracts::{
    JobId, JobKind, JobStatus, JobView, StopCause, StopResult, TaskJobsService,
};

const LIST_PATH: &str = "/api/v2/task";
const GET_PATH: &str = "/api/v2/task/{task_id}";
const CANCEL_PATH: &str = "/api/v2/task/{task_id}/cancel";

/// 任务接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: LIST_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "task registry is unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: GET_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "task registry is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: CANCEL_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "task registry is unavailable",
    },
];

/// 一个已激活代次的任务注册表句柄，随路由闭包共享。
#[derive(Clone)]
struct HttpState {
    jobs: Option<TaskJobsService>,
}

impl HttpState {
    fn new(jobs: Option<TaskJobsService>) -> Self {
        Self { jobs }
    }

    /// `GET /api/v2/task`（`task.list`）。
    async fn list(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<TaskListQuery>, axum::extract::rejection::QueryRejection>,
    ) -> Response {
        // 与迁移前一致：查询解析失败先于身份判断返回 400。
        let Ok(Query(query)) = query else {
            return invalid_query();
        };
        if let Err(response) = require_read(principal) {
            return response;
        }
        let Some(jobs) = self.jobs.as_ref() else {
            return unavailable();
        };
        let mut resources: Vec<TaskResource> = Vec::new();
        let views = match &query.session_id {
            Some(session_id) => jobs.registry().list(&SessionId::new(session_id.clone())),
            None => jobs.registry().list_all(),
        };
        resources.extend(views.into_iter().map(resource));
        if let Some(status) = query.status {
            let expected = wire_status(status);
            resources.retain(|item| item.status == expected);
        }
        ([(header::CACHE_CONTROL, "no-store")], Json(resources)).into_response()
    }

    /// `GET /api/v2/task/{task_id}`（`task.get`）。
    async fn get_task(&self, principal: Option<RequestPrincipal>, task_id: String) -> Response {
        if let Err(response) = require_read(principal) {
            return response;
        }
        let Some(jobs) = self.jobs.as_ref() else {
            return unavailable();
        };
        let Some(view) = jobs.registry().get(&JobId::new(task_id)) else {
            return not_found();
        };
        ([(header::CACHE_CONTROL, "no-store")], Json(resource(view))).into_response()
    }

    /// `POST /api/v2/task/{task_id}/cancel`（`task.cancel`）。
    async fn cancel(&self, principal: Option<RequestPrincipal>, task_id: String) -> Response {
        if let Err(response) = require_write(principal) {
            return response;
        }
        let Some(jobs) = self.jobs.as_ref() else {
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
}

/// 读接口接受任何已鉴别的调用者；宿主中间件已按 GET 要求 read 作用域。
fn require_read(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    principal.map(|_| ()).ok_or_else(unauthorized)
}

/// 取消接口接受任何已鉴别的调用者；宿主中间件已按 POST 要求 write 作用域。
fn require_write(principal: Option<RequestPrincipal>) -> Result<(), Response> {
    principal.map(|_| ()).ok_or_else(unauthorized)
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

fn resource(view: JobView) -> TaskResource {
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

/// 为当前代次登记全部任务路由。任何一条登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    service: TaskJobsService,
) -> io::Result<()> {
    let state = HttpState::new(Some(service));

    let jobs = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        LIST_PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<TaskListQuery>, axum::extract::rejection::QueryRejection>| {
            let jobs = jobs.clone();
            async move {
                jobs.list(principal.map(|Extension(principal)| principal), query)
                    .await
            }
        },
    )?;

    let jobs = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        GET_PATH,
        move |principal: Option<Extension<RequestPrincipal>>, Path(task_id): Path<String>| {
            let jobs = jobs.clone();
            async move {
                jobs.get_task(principal.map(|Extension(principal)| principal), task_id)
                    .await
            }
        },
    )?;

    let jobs = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        CANCEL_PATH,
        move |principal: Option<Extension<RequestPrincipal>>, Path(task_id): Path<String>| {
            let jobs = jobs.clone();
            async move {
                jobs.cancel(principal.map(|Extension(principal)| principal), task_id)
                    .await
            }
        },
    )?;

    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/http/tests.rs"]
mod tests;
