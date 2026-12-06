//! 问答域的三个对外接口：列表、答复与拒绝。
//!
//! 契约里的路径不带版本前缀，宿主把同一组 handler 同时挂在 `/api/v1` 与
//! `/api/v2` 下；路径参数在服务端使用 snake_case，与其余路由保持一致。三个接口
//! 都不返回外壳，成功体就是契约声明的 DTO 本身，错误体使用统一的 Problem Details。

use crate::models::{RequestIdentity, ServerState};
use crate::service::LocalAccess;
use crate::write_json::WriteJson;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_tool_ask_user::{PendingQuestion, QuestionAnswer, QuestionToolError};
use core_wire::requests::question::{QuestionRejectQuery, QuestionReplyBody};
use core_wire::responses::question::{QuestionListResponse200, QuestionRequest};
use core_wire::{ErrorResponse, events::question::QuestionInfo};
use identity_and_credentials_contracts::TokenScope;
use serde::Deserialize;

/// `question.list`：`GET /question`，v1 和 v2 的定义相同。
pub(crate) const LIST_PATHS: [&str; 2] = ["/api/v1/question", "/api/v2/question"];
/// `question.reply`：`POST /question/{requestID}/reply`，v1 和 v2 的定义相同。
pub(crate) const REPLY_PATHS: [&str; 2] = [
    "/api/v1/question/{request_id}/reply",
    "/api/v2/question/{request_id}/reply",
];
/// `question.reject`：`POST /question/{requestID}/reject`，v1 和 v2 的定义相同。
pub(crate) const REJECT_PATHS: [&str; 2] = [
    "/api/v1/question/{request_id}/reject",
    "/api/v2/question/{request_id}/reject",
];

/// 列表与回复共用的查询参数。
///
/// `directory` 是唯一真正参与收敛的维度；`workspace` 在契约里只是名义维度，不用作
/// 隔离键，因此这里接受它但不据此过滤。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuestionQuery {
    pub directory: Option<String>,
    #[allow(dead_code)]
    pub workspace: Option<String>,
}

impl QuestionQuery {
    fn directory(&self) -> Option<&str> {
        self.directory.as_deref().filter(|value| !value.is_empty())
    }
}

/// 列出仍然挂起的问答请求。
///
/// 没有挂起项时返回空数组而不是 `null`：客户端据此清空卡片，无需区分两种“没有”。
pub(crate) async fn list(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    query: Result<Query<QuestionQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return invalid_query();
    };
    let Some((owner, _)) = identify(&state, &headers, access.as_ref(), TokenScope::Read) else {
        return unauthorized();
    };
    let Some(service) = state.ask_user_question().cloned() else {
        return unavailable();
    };
    let pending = service.tool().store().list(&owner, None, query.directory());
    let body: QuestionListResponse200 = pending.iter().map(question_request).collect();
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// 提交答案。
///
/// `answers` 与 `questions` 按位置对应：内层数组是多选结果，自由文本作为其中一个
/// 元素，跳过该题则为空数组。数量不一致直接拒绝，不猜测缺项。
pub(crate) async fn reply(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    query: Result<Query<QuestionQuery>, axum::extract::rejection::QueryRejection>,
    WriteJson(body): WriteJson<QuestionReplyBody>,
) -> Response {
    let Ok(Query(query)) = query else {
        return invalid_query();
    };
    let Some((owner, device)) = identify(&state, &headers, access.as_ref(), TokenScope::Write)
    else {
        return unauthorized();
    };
    let Some(service) = state.ask_user_question().cloned() else {
        return unavailable();
    };
    let Some(pending) = owned(
        &service,
        &owner,
        device.as_deref(),
        &request_id,
        query.directory(),
    ) else {
        return not_found();
    };
    let answers = match project_answers(&pending, &body.answers) {
        Ok(answers) => answers,
        Err(error) => return tool_error(error),
    };
    let outcome = settle(access, move || {
        service.tool().reply(&request_id, answers).map(|_| ())
    });
    outcome.await.map_or_else(tool_error, |()| boolean(true))
}

/// 拒绝回答。拒绝与答复一样是一次性终态。
pub(crate) async fn reject(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    query: Result<Query<QuestionRejectQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return invalid_query();
    };
    let Some((owner, device)) = identify(&state, &headers, access.as_ref(), TokenScope::Write)
    else {
        return unauthorized();
    };
    let Some(service) = state.ask_user_question().cloned() else {
        return unavailable();
    };
    if owned(
        &service,
        &owner,
        device.as_deref(),
        &request_id,
        query.directory.as_deref().filter(|value| !value.is_empty()),
    )
    .is_none()
    {
        return not_found();
    }
    let outcome = settle(access, move || service.tool().reject(&request_id, None));
    outcome.await.map_or_else(tool_error, |()| boolean(true))
}

/// 在阻塞线程上执行一次持久写入。
///
/// 与审批、通知的写接口一致：SQLite 写入不占用异步线程，并且请求断开也不释放实例锁，
/// 已接纳的提交会继续完成。线程本身失败时按结果未知处理，返回不可用。
async fn settle(
    access: Option<Extension<LocalAccess>>,
    run: impl FnOnce() -> Result<(), QuestionToolError> + Send + 'static,
) -> Result<(), QuestionToolError> {
    let lease = access.map(|access| access.instance_lease());
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        run()
    })
    .await
    .unwrap_or(Err(QuestionToolError::Store(
        codeagent_plugin_tool_ask_user::QuestionStoreError::Persistence,
    )))
}

/// 把挂起记录投影成契约声明的问答请求。
fn question_request(pending: &PendingQuestion) -> QuestionRequest {
    QuestionRequest {
        id: pending.id.clone(),
        session_id: pending.session_id.clone(),
        questions: pending
            .questions
            .iter()
            .map(|question| QuestionInfo {
                question: question.question.clone(),
                header: question.header.clone(),
                options: question
                    .options
                    .iter()
                    .map(|option| core_wire::events::question::QuestionOption {
                        label: option.label.clone(),
                        description: option.description.clone(),
                        preview: option.preview.clone(),
                    })
                    .collect(),
                multi_select: question.multi_select,
            })
            .collect(),
        tool: pending
            .tool
            .as_ref()
            .map(|tool| core_wire::events::question::QuestionTool {
                message_id: tool.message_id.clone(),
                call_id: tool.call_id.clone(),
            }),
        agent_id: pending.agent.as_ref().map(|agent| agent.id.clone()),
        agent_name: pending.agent.as_ref().and_then(|agent| agent.name.clone()),
        agent_color: pending.agent.as_ref().and_then(|agent| agent.color.clone()),
    }
}

/// 把契约的 `string[][]` 投影成逐题回答。
///
/// 数量不一致在这里就被拒绝，避免“多传几组”被截断后当成合法请求。
fn project_answers(
    pending: &PendingQuestion,
    answers: &[Vec<String>],
) -> Result<Vec<QuestionAnswer>, QuestionToolError> {
    codeagent_plugin_tool_ask_user::project_wire_answers(&pending.questions, answers)
}

/// 归属校验：只有会话所有者可以答复或拒绝自己的提问。
///
/// 路径参数不是会话或轮次，通用的资源归属中间件不会生效，因此这里显式校验。
/// `directory` 与列表接口使用同一个维度：客户端指明目录时，只能收口该目录下的
/// 提问，否则同一所有者在别的目录留下的卡片会被误关。
fn owned(
    service: &codeagent_plugin_tool_ask_user::AskUserQuestionService,
    owner: &str,
    _device: Option<&str>,
    request_id: &str,
    directory: Option<&str>,
) -> Option<PendingQuestion> {
    service
        .tool()
        .store()
        .pending(request_id)
        .filter(|pending| pending.owner_id == owner)
        .filter(|pending| pending.in_directory(directory))
}

/// 从请求头与本地访问扩展推导调用方。
///
/// 设计给问答域规定了 `questions:read` 与 `questions:reply` 两个专用 scope；当前
/// 令牌 scope 枚举还没有这两项，因此分别复用只读与写入 scope，等契约补齐后再替换。
fn identify(
    state: &ServerState,
    headers: &HeaderMap,
    access: Option<&Extension<LocalAccess>>,
    scope: TokenScope,
) -> Option<(String, Option<String>)> {
    match state.identify(headers, scope) {
        Some(RequestIdentity::Launcher) => Some(("local-user".to_owned(), None)),
        Some(RequestIdentity::Device {
            owner_id,
            device_id,
        }) if access.is_some() => Some((owner_id, Some(device_id))),
        _ => None,
    }
}

fn boolean(value: bool) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn invalid_query() -> Response {
    problem(
        StatusCode::BAD_REQUEST,
        "validation",
        "invalid question query",
    )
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
        "question service is unavailable",
    )
}

fn not_found() -> Response {
    problem(
        StatusCode::NOT_FOUND,
        "question.not_found",
        "question request not found",
    )
}

fn tool_error(error: QuestionToolError) -> Response {
    match error {
        QuestionToolError::AnswerCount { .. } => problem(
            StatusCode::BAD_REQUEST,
            "validation",
            "answers must match the number of questions",
        ),
        QuestionToolError::Store(codeagent_plugin_tool_ask_user::QuestionStoreError::NotFound) => {
            not_found()
        }
        // 存储暂时不可写：请求本身没有问题，提交仍然有效，客户端可以重试。
        QuestionToolError::Store(
            codeagent_plugin_tool_ask_user::QuestionStoreError::Persistence,
        ) => unavailable(),
        QuestionToolError::Store(_) => problem(
            StatusCode::CONFLICT,
            "conflict",
            "question request can no longer be settled",
        ),
        QuestionToolError::Invalid(_) | QuestionToolError::Malformed(_) => problem(
            StatusCode::BAD_REQUEST,
            "validation",
            "question request is invalid",
        ),
    }
}

fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}
