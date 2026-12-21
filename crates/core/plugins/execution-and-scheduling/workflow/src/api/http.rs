//! Workflow 的 7 条对内 REST 路由。
//!
//! 路由按冻结契约的路径与语义实现：模板、运行列表、运行、详情、中止、跳过、重试。
//! 运行请求立即返回"已启动"（`status: "running"`），随后用列表/详情查询进展。
//! 字段采用契约里的 camelCase 名称；传输 DTO 的最终对齐留给接线阶段。

use std::sync::Arc;

use agent_plugin_http::{
    ApiError, ApiErrorCode, HttpRegistrar, Json as ApiJson, Method, Path as ApiPath,
    StatusCode as ApiStatus,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use cordis_plugin_sdk::PluginRunContext;
use core_wire::requests::workflow::{
    WorkflowAbortPath, WorkflowGetInstancePath, WorkflowRetryAgentPath, WorkflowRunBody,
    WorkflowRunPath, WorkflowSkipAgentPath,
};
use core_wire::responses::workflow::{
    WorkflowAbortResponse, WorkflowInfo, WorkflowPhase, WorkflowRetryAgentResponse,
    WorkflowRunArtifact, WorkflowRunDetail, WorkflowRunResponse, WorkflowRunResponseStatus,
    WorkflowRunsListResponse, WorkflowSkipAgentResponse, WorkflowTemplatesResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::workflow::api::service::{ServiceError, WorkflowService};
use crate::workflow::api::views;
use crate::workflow::execution::sandbox::CallerIdentity;
use crate::workflow::runs::progress::ProgressEntry;

/// `POST /workflow/{workflowName}/run` 的请求体。
///
/// 字段与冻结契约一致：只接受 `session_id` / `args` / `directory`，未声明字段拒绝。
/// 续跑仍走服务层（契约的请求体没有 `resumeFromRunId`）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunBody {
    /// 调用方会话标识，必填且非空。
    session_id: String,
    /// 只读入参的 JSON 文本。
    #[serde(default)]
    #[allow(dead_code)]
    args: Option<String>,
    /// 可选的项目目录（本服务使用固定目录，暂不使用）。
    #[serde(default)]
    #[allow(dead_code)]
    directory: Option<String>,
}

/// 构造 Workflow 路由。
pub fn router(service: Arc<WorkflowService>) -> Router {
    Router::new()
        .route("/workflow/templates", get(templates))
        .route("/workflow/list", get(list))
        .route("/workflow/{workflowName}/run", post(run))
        .route("/workflow/{runId}", get(detail))
        .route("/workflow/{runId}/abort", post(abort))
        .route("/workflow/{runId}/agents/{agentId}/skip", post(skip))
        .route("/workflow/{runId}/agents/{agentId}/retry", post(retry))
        .with_state(service)
}

/// `GET /workflow/templates`。
async fn templates(State(service): State<Arc<WorkflowService>>) -> Json<WorkflowTemplatesResponse> {
    Json(WorkflowTemplatesResponse {
        workflows: service
            .templates()
            .into_iter()
            .map(|template| WorkflowInfo {
                name: template.name,
                description: template.description,
                argument_hint: None,
                source: Some(template.source.as_str().to_owned()),
                version: None,
                aliases: None,
                allowed_tools: None,
                disallowed_tools: None,
                model: None,
                is_hidden: Some(false),
            })
            .collect(),
    })
}

/// `GET /workflow/list`。
async fn list(
    State(service): State<Arc<WorkflowService>>,
) -> Result<Json<WorkflowRunsListResponse>, Response> {
    let runs = service.runs().map_err(failure)?;
    Ok(Json(WorkflowRunsListResponse {
        runs: runs
            .iter()
            .map(|summary| artifact(&service, summary))
            .collect(),
    }))
}

/// 列表项：补齐路径、耗时与时间戳。
fn artifact(service: &WorkflowService, summary: &views::RunSummary) -> WorkflowRunArtifact {
    let (script_path, journal_path, transcript_subdir) = run_paths(service, &summary.run_id);
    let duration_ms = summary
        .ended_at_ms
        .map(|end| end.saturating_sub(summary.started_at_ms) as f64)
        .unwrap_or(0.0);
    WorkflowRunArtifact {
        run_id: summary.run_id.clone(),
        task_id: summary.task_id.clone(),
        workflow_name: summary.name.clone(),
        description: None,
        status: summary.status.as_str().to_owned(),
        script_path,
        journal_path,
        transcript_subdir,
        agent_count: summary.agent_count as f64,
        total_tokens: 0.0,
        total_tool_calls: 0.0,
        duration_ms,
        start_time: summary.started_at_ms as f64,
        end_time: summary.ended_at_ms.map(|end| end as f64),
        timestamp: format_timestamp(summary.started_at_ms),
        error: summary.error.clone(),
    }
}

/// 一次运行的三个规范化路径：脚本、归档、代理记录子目录。
fn run_paths(service: &WorkflowService, run_id: &str) -> (String, String, String) {
    let directory = service.directory().join(run_id);
    (
        directory.join("script.js").display().to_string(),
        directory.join("journal.jsonl").display().to_string(),
        "agents".to_owned(),
    )
}

/// `POST /workflow/{workflowName}/run`。
async fn run(
    State(service): State<Arc<WorkflowService>>,
    Path(workflow_name): Path<String>,
    Json(body): Json<RunBody>,
) -> Result<Json<WorkflowRunResponse>, Response> {
    if body.session_id.is_empty() {
        return Err(Response(
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid" })),
        ));
    }
    let caller = CallerIdentity::new(&body.session_id, &body.session_id);
    service
        .start_named_with_options(
            &workflow_name,
            body.args.as_deref().unwrap_or("null"),
            Some(&caller),
            now_ms(),
        )
        .map_err(failure)?;
    // 冻结契约的响应只有四个字段；运行标识通过运行时列表取得。
    Ok(Json(WorkflowRunResponse {
        workflow_name: workflow_name.clone(),
        status: WorkflowRunResponseStatus::Running,
        input: workflow_name,
        session_id: body.session_id,
    }))
}

/// `GET /workflow/{runId}`。
async fn detail(
    State(service): State<Arc<WorkflowService>>,
    Path(run_id): Path<String>,
) -> Result<Json<WorkflowRunDetail>, Response> {
    let detail = service.detail(&run_id).map_err(failure)?;
    let (script_path, journal_path, transcript_subdir) = run_paths(&service, &run_id);
    let output_path = service
        .directory()
        .join(&run_id)
        .join("output.json")
        .display()
        .to_string();
    let duration_ms = detail
        .ended_at_ms
        .map(|end| end.saturating_sub(detail.started_at_ms) as f64)
        .unwrap_or(0.0);
    Ok(Json(WorkflowRunDetail {
        run_id: detail.run_id,
        task_id: detail.task_id,
        workflow_name: detail.name,
        description: None,
        status: detail.status.as_str().to_owned(),
        script_path: script_path.clone(),
        script_snapshot: Some(script_path),
        journal_path,
        output_path: Some(output_path),
        transcript_subdir,
        resume_from_run_id: None,
        agent_count: detail.agents.len() as f64,
        total_tokens: 0.0,
        total_tool_calls: 0.0,
        cache_hits: None,
        child_workflow_count: None,
        budget: None,
        logs: detail.logs,
        phases: detail
            .phases
            .into_iter()
            .map(|title| WorkflowPhase {
                title,
                detail: None,
            })
            .collect(),
        pattern_hints: None,
        workflow_progress: detail.progress.iter().map(progress_json).collect(),
        duration_ms,
        start_time: detail.started_at_ms as f64,
        end_time: detail.ended_at_ms.map(|end| end as f64),
        timestamp: format_timestamp(detail.started_at_ms),
        result: detail.result,
        error: detail.error,
    }))
}

/// `POST /workflow/{runId}/abort`。
async fn abort(
    State(service): State<Arc<WorkflowService>>,
    Path(run_id): Path<String>,
) -> Result<Json<WorkflowAbortResponse>, Response> {
    service.abort(&run_id, now_ms()).map_err(failure)?;
    Ok(Json(WorkflowAbortResponse {
        run_id,
        aborted: true,
    }))
}

/// `POST /workflow/{runId}/agents/{agentId}/skip`。
async fn skip(
    State(service): State<Arc<WorkflowService>>,
    Path((run_id, agent_id)): Path<(String, String)>,
) -> Result<Json<WorkflowSkipAgentResponse>, Response> {
    service.skip(&run_id, &agent_id).map_err(failure)?;
    Ok(Json(WorkflowSkipAgentResponse {
        run_id,
        agent_id,
        skipped: true,
    }))
}

/// `POST /workflow/{runId}/agents/{agentId}/retry`。
async fn retry(
    State(service): State<Arc<WorkflowService>>,
    Path((run_id, agent_id)): Path<(String, String)>,
) -> Result<Json<WorkflowRetryAgentResponse>, Response> {
    service.retry(&run_id, &agent_id).map_err(failure)?;
    Ok(Json(WorkflowRetryAgentResponse {
        run_id,
        agent_id,
        retried: true,
    }))
}

/// 路由错误响应。
struct Response(StatusCode, Json<Value>);

impl IntoResponse for Response {
    fn into_response(self) -> axum::response::Response {
        (self.0, self.1).into_response()
    }
}

/// 把服务错误映射成 HTTP 状态码与固定错误码。
fn failure(error: ServiceError) -> Response {
    let (status, code) = match error {
        ServiceError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        ServiceError::Rejected(_) | ServiceError::Control(_) => (StatusCode::CONFLICT, "conflict"),
        ServiceError::Run(_) | ServiceError::Io(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    };
    Response(status, Json(json!({ "error": code })))
}

/// 一条进度条目的 JSON 形状（条目结构由实现定义，不进入契约）。
fn progress_json(entry: &ProgressEntry) -> Value {
    match entry {
        ProgressEntry::Phase { title, completed } => json!({
            "kind": "phase",
            "title": title,
            "completed": completed,
        }),
        ProgressEntry::Agent {
            agent_id,
            label,
            status,
            attempts,
            error,
        } => json!({
            "kind": "agent",
            "agentId": agent_id,
            "label": label,
            "status": status.as_str(),
            "attempts": attempts,
            "error": error,
        }),
    }
}

/// 当前 Unix 毫秒。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// 把 7 条路由登记到宿主 HTTP 服务上；路由随插件代次撤销。
pub fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    service: Arc<WorkflowService>,
) -> std::io::Result<()> {
    let templates = Arc::clone(&service);
    http.register(ctx, Method::GET, "/workflow/templates", move || {
        let service = Arc::clone(&templates);
        async move { ApiJson(templates_response(&service)) }
    })?;

    let list = Arc::clone(&service);
    http.register(ctx, Method::GET, "/workflow/list", move || {
        let service = Arc::clone(&list);
        async move { list_response(&service).map(ApiJson).map_err(api_error) }
    })?;

    let run = Arc::clone(&service);
    http.register(
        ctx,
        Method::POST,
        "/workflow/{workflowName}/run",
        move |ApiPath(WorkflowRunPath { workflow_name }): ApiPath<WorkflowRunPath>,
              ApiJson(body): ApiJson<WorkflowRunBody>| {
            let service = Arc::clone(&run);
            async move {
                if body.session_id.is_empty() {
                    return Err(ApiError::new(
                        ApiStatus::BAD_REQUEST,
                        ApiErrorCode::InvalidRequest,
                        "session_id must not be empty",
                    )
                    .expect("bad request allows the invalid-request code"));
                }
                let caller = CallerIdentity::new(&body.session_id, &body.session_id);
                service
                    .start_named_with_options(
                        &workflow_name,
                        body.args.as_deref().unwrap_or("null"),
                        Some(&caller),
                        now_ms(),
                    )
                    .map_err(api_error)?;
                Ok(ApiJson(WorkflowRunResponse {
                    workflow_name: workflow_name.clone(),
                    status: WorkflowRunResponseStatus::Running,
                    input: workflow_name,
                    session_id: body.session_id,
                }))
            }
        },
    )?;

    let detail = Arc::clone(&service);
    http.register(
        ctx,
        Method::GET,
        "/workflow/{runId}",
        move |ApiPath(WorkflowGetInstancePath { run_id }): ApiPath<WorkflowGetInstancePath>| {
            let service = Arc::clone(&detail);
            async move {
                detail_response(&service, &run_id)
                    .map(ApiJson)
                    .map_err(api_error)
            }
        },
    )?;

    let abort = Arc::clone(&service);
    http.register(
        ctx,
        Method::POST,
        "/workflow/{runId}/abort",
        move |ApiPath(WorkflowAbortPath { run_id }): ApiPath<WorkflowAbortPath>| {
            let service = Arc::clone(&abort);
            async move { abort_result(&service, run_id) }
        },
    )?;

    let skip = Arc::clone(&service);
    http.register(
        ctx,
        Method::POST,
        "/workflow/{runId}/agents/{agentId}/skip",
        move |ApiPath(path): ApiPath<WorkflowSkipAgentPath>| {
            let service = Arc::clone(&skip);
            async move { skip_result(&service, path.run_id, path.agent_id) }
        },
    )?;

    http.register(
        ctx,
        Method::POST,
        "/workflow/{runId}/agents/{agentId}/retry",
        move |ApiPath(path): ApiPath<WorkflowRetryAgentPath>| {
            let service = Arc::clone(&service);
            async move { retry_result(&service, path.run_id, path.agent_id) }
        },
    )
}

/// 模板响应。
fn templates_response(service: &WorkflowService) -> WorkflowTemplatesResponse {
    WorkflowTemplatesResponse {
        workflows: service
            .templates()
            .into_iter()
            .map(|template| WorkflowInfo {
                name: template.name,
                description: template.description,
                argument_hint: None,
                source: Some(template.source.as_str().to_owned()),
                version: None,
                aliases: None,
                allowed_tools: None,
                disallowed_tools: None,
                model: None,
                is_hidden: Some(false),
            })
            .collect(),
    }
}

/// 运行列表响应。
fn list_response(service: &WorkflowService) -> Result<WorkflowRunsListResponse, ServiceError> {
    let runs = service.runs()?;
    Ok(WorkflowRunsListResponse {
        runs: runs
            .iter()
            .map(|summary| artifact(service, summary))
            .collect(),
    })
}

/// 运行详情响应。
fn detail_response(
    service: &WorkflowService,
    run_id: &str,
) -> Result<WorkflowRunDetail, ServiceError> {
    let detail = service.detail(run_id)?;
    let (script_path, journal_path, transcript_subdir) = run_paths(service, run_id);
    let output_path = service
        .directory()
        .join(run_id)
        .join("output.json")
        .display()
        .to_string();
    let duration_ms = detail
        .ended_at_ms
        .map(|end| end.saturating_sub(detail.started_at_ms) as f64)
        .unwrap_or(0.0);
    Ok(WorkflowRunDetail {
        run_id: detail.run_id,
        task_id: detail.task_id,
        workflow_name: detail.name,
        description: None,
        status: detail.status.as_str().to_owned(),
        script_path: script_path.clone(),
        script_snapshot: Some(script_path),
        journal_path,
        output_path: Some(output_path),
        transcript_subdir,
        resume_from_run_id: None,
        agent_count: detail.agents.len() as f64,
        total_tokens: 0.0,
        total_tool_calls: 0.0,
        cache_hits: None,
        child_workflow_count: None,
        budget: None,
        logs: detail.logs,
        phases: detail
            .phases
            .into_iter()
            .map(|title| WorkflowPhase {
                title,
                detail: None,
            })
            .collect(),
        pattern_hints: None,
        workflow_progress: detail.progress.iter().map(progress_json).collect(),
        duration_ms,
        start_time: detail.started_at_ms as f64,
        end_time: detail.ended_at_ms.map(|end| end as f64),
        timestamp: format_timestamp(detail.started_at_ms),
        result: detail.result,
        error: detail.error,
    })
}

/// 中止结果的固定形状。
fn abort_result(
    service: &WorkflowService,
    run_id: String,
) -> Result<ApiJson<WorkflowAbortResponse>, ApiError> {
    service.abort(&run_id, now_ms()).map_err(api_error)?;
    Ok(ApiJson(WorkflowAbortResponse {
        run_id,
        aborted: true,
    }))
}

/// 跳过结果的固定形状。
fn skip_result(
    service: &WorkflowService,
    run_id: String,
    agent_id: String,
) -> Result<ApiJson<WorkflowSkipAgentResponse>, ApiError> {
    service.skip(&run_id, &agent_id).map_err(api_error)?;
    Ok(ApiJson(WorkflowSkipAgentResponse {
        run_id,
        agent_id,
        skipped: true,
    }))
}

/// 重试结果的固定形状。
fn retry_result(
    service: &WorkflowService,
    run_id: String,
    agent_id: String,
) -> Result<ApiJson<WorkflowRetryAgentResponse>, ApiError> {
    service.retry(&run_id, &agent_id).map_err(api_error)?;
    Ok(ApiJson(WorkflowRetryAgentResponse {
        run_id,
        agent_id,
        retried: true,
    }))
}

/// 服务错误到宿主 HTTP 错误的固定映射。
fn api_error(error: ServiceError) -> ApiError {
    match error {
        ServiceError::NotFound(_) => ApiError::new(
            ApiStatus::NOT_FOUND,
            ApiErrorCode::NotFound,
            "the workflow run was not found",
        )
        .expect("not found allows the not-found code"),
        ServiceError::Rejected(_) | ServiceError::Control(_) => ApiError::new(
            ApiStatus::CONFLICT,
            ApiErrorCode::Conflict,
            "the workflow request was rejected",
        )
        .expect("conflict allows the conflict code"),
        ServiceError::Run(_) | ServiceError::Io(_) => ApiError::new(
            ApiStatus::INTERNAL_SERVER_ERROR,
            ApiErrorCode::ServerError,
            "the workflow failed",
        )
        .expect("server errors allow the server-error code"),
    }
}
/// 把 Unix 毫秒格式化成 UTC 的 RFC 3339 秒级时间戳。
pub fn format_timestamp(ms: u64) -> String {
    let seconds = ms / 1000;
    let days = (seconds / 86_400) as i64;
    let remainder = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = remainder / 3_600;
    let minute = (remainder % 3_600) / 60;
    let second = remainder % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// 把自 1970-01-01 起的天数换算成公历年月日（Howard Hinnant 的算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}
