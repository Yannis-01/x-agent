//! `/api/v1|v2/question` 的协议适配。
//!
//! 路由由本插件在激活时登记，随插件代次一起撤销；鉴权由宿主访问中间件完成，
//! 处理器只读取请求扩展里的 `RequestPrincipal`。这里负责查询参数与请求体解码、
//! 提问归属校验，以及把问答工具的错误映射成稳定的 Problem Details。

use crate::{
    AskUserQuestionService, PendingQuestion, QuestionAnswer, QuestionStoreError, QuestionToolError,
    project_wire_answers,
};
use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    Json,
    extract::{
        Extension, FromRequest, Path, Query, Request,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use core_wire::events::question::{QuestionInfo, QuestionOption, QuestionTool};
use core_wire::requests::question::{QuestionRejectQuery, QuestionReplyBody};
use core_wire::responses::question::{QuestionListResponse200, QuestionRequest};
use serde::Deserialize;
use std::{io, sync::Arc};

/// `question.list`：`GET /question`，v1 和 v2 的定义相同。
const LIST_PATHS: [&str; 2] = ["/api/v1/question", "/api/v2/question"];
/// `question.reply`：`POST /question/{requestID}/reply`，v1 和 v2 的定义相同。
const REPLY_PATHS: [&str; 2] = [
    "/api/v1/question/{request_id}/reply",
    "/api/v2/question/{request_id}/reply",
];
/// `question.reject`：`POST /question/{requestID}/reject`，v1 和 v2 的定义相同。
const REJECT_PATHS: [&str; 2] = [
    "/api/v1/question/{request_id}/reject",
    "/api/v2/question/{request_id}/reject",
];

/// 问答接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/question",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "question service is unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/question",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "question service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/question/{request_id}/reply",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "question service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/question/{request_id}/reply",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "question service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/question/{request_id}/reject",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "question service is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/question/{request_id}/reject",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "question service is unavailable",
    },
];

/// 列表与回复共用的查询参数。
///
/// `directory` 是唯一真正参与收敛的维度；`workspace` 在契约里只是名义维度，不用作
/// 隔离键，因此这里接受它但不据此过滤。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionQuery {
    directory: Option<String>,
    #[allow(dead_code)]
    workspace: Option<String>,
}

impl QuestionQuery {
    fn directory(&self) -> Option<&str> {
        self.directory.as_deref().filter(|value| !value.is_empty())
    }
}

/// 为当前代次登记问答域的六个路由。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    context: Context,
) -> io::Result<()> {
    let routes = Arc::new(QuestionRoutes { context });
    for path in LIST_PATHS {
        let routes = Arc::clone(&routes);
        registrar.register(
            ctx,
            Method::GET,
            path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  query: Result<Query<QuestionQuery>, QueryRejection>| {
                let routes = Arc::clone(&routes);
                async move { routes.list(principal, query).await }
            },
        )?;
    }
    for path in REPLY_PATHS {
        let routes = Arc::clone(&routes);
        registrar.register(
            ctx,
            Method::POST,
            path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  request_id: Path<String>,
                  query: Result<Query<QuestionQuery>, QueryRejection>,
                  body: ReplyJson| {
                let routes = Arc::clone(&routes);
                async move { routes.reply(principal, request_id, query, body).await }
            },
        )?;
    }
    for path in REJECT_PATHS {
        let routes = Arc::clone(&routes);
        registrar.register(
            ctx,
            Method::POST,
            path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  request_id: Path<String>,
                  query: Result<Query<QuestionRejectQuery>, QueryRejection>| {
                let routes = Arc::clone(&routes);
                async move { routes.reject(principal, request_id, query).await }
            },
        )?;
    }
    Ok(())
}

struct QuestionRoutes {
    context: Context,
}

impl QuestionRoutes {
    /// 列出仍然挂起的问答请求。
    ///
    /// 没有挂起项时返回空数组而不是 `null`：客户端据此清空卡片，无需区分两种“没有”。
    async fn list(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        query: Result<Query<QuestionQuery>, QueryRejection>,
    ) -> Response {
        let Ok(Query(query)) = query else {
            return invalid_query();
        };
        let Some(owner) = owner(principal) else {
            return unauthorized();
        };
        let pending = match self
            .with_service(|service| service.tool().store().list(&owner, None, query.directory()))
        {
            Ok(pending) => pending,
            Err(response) => return response,
        };
        let body: QuestionListResponse200 = pending.iter().map(question_request).collect();
        ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
    }

    /// 提交答案。
    ///
    /// `answers` 与 `questions` 按位置对应：内层数组是多选结果，自由文本作为其中一个
    /// 元素，跳过该题则为空数组。数量不一致直接拒绝，不猜测缺项。
    async fn reply(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        Path(request_id): Path<String>,
        query: Result<Query<QuestionQuery>, QueryRejection>,
        body: ReplyJson,
    ) -> Response {
        let Ok(Query(query)) = query else {
            return invalid_query();
        };
        let Some(owner) = owner(principal) else {
            return unauthorized();
        };
        let service = match self.context.get::<AskUserQuestionService>() {
            Ok(service) => service,
            Err(_) => return unavailable(),
        };
        let pending = match service
            .call(|service, _| owned(service, &owner, &request_id, query.directory()))
        {
            Ok(pending) => pending,
            Err(_) => return unavailable(),
        };
        let Some(pending) = pending else {
            return not_found();
        };
        let answers = match project_answers(&pending, &body.0.answers) {
            Ok(answers) => answers,
            Err(error) => return tool_error(error),
        };
        settle(move || {
            service
                .call(|service, _| service.tool().reply(&request_id, answers).map(|_| ()))
                .unwrap_or(Err(QuestionToolError::Store(
                    QuestionStoreError::Persistence,
                )))
        })
        .await
        .map_or_else(tool_error, |()| boolean(true))
    }

    /// 拒绝回答。拒绝与答复一样是一次性终态。
    async fn reject(
        &self,
        principal: Option<Extension<RequestPrincipal>>,
        Path(request_id): Path<String>,
        query: Result<Query<QuestionRejectQuery>, QueryRejection>,
    ) -> Response {
        let Ok(Query(query)) = query else {
            return invalid_query();
        };
        let Some(owner) = owner(principal) else {
            return unauthorized();
        };
        let service = match self.context.get::<AskUserQuestionService>() {
            Ok(service) => service,
            Err(_) => return unavailable(),
        };
        let directory = query.directory.as_deref().filter(|value| !value.is_empty());
        let pending =
            match service.call(|service, _| owned(service, &owner, &request_id, directory)) {
                Ok(pending) => pending,
                Err(_) => return unavailable(),
            };
        if pending.is_none() {
            return not_found();
        }
        settle(move || {
            service
                .call(|service, _| service.tool().reject(&request_id, None))
                .unwrap_or(Err(QuestionToolError::Store(
                    QuestionStoreError::Persistence,
                )))
        })
        .await
        .map_or_else(tool_error, |()| boolean(true))
    }

    fn with_service<T>(
        &self,
        run: impl FnOnce(&AskUserQuestionService) -> T,
    ) -> Result<T, Response> {
        let service = self
            .context
            .get::<AskUserQuestionService>()
            .map_err(|_| unavailable())?;
        service
            .call(|service, _| run(service))
            .map_err(|_| unavailable())
    }
}

/// 在阻塞线程上执行一次持久写入。
///
/// 与审批、通知的写接口一致：SQLite 写入不占用异步线程，并且请求断开也不改变
/// 已接纳提交的结果。线程本身失败时按结果未知处理，返回不可用。
async fn settle(
    run: impl FnOnce() -> Result<(), QuestionToolError> + Send + 'static,
) -> Result<(), QuestionToolError> {
    tokio::task::spawn_blocking(run)
        .await
        .unwrap_or(Err(QuestionToolError::Store(
            QuestionStoreError::Persistence,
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
                    .map(|option| QuestionOption {
                        label: option.label.clone(),
                        description: option.description.clone(),
                        preview: option.preview.clone(),
                    })
                    .collect(),
                multi_select: question.multi_select,
            })
            .collect(),
        tool: pending.tool.as_ref().map(|tool| QuestionTool {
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
    project_wire_answers(&pending.questions, answers)
}

/// 归属校验：只有会话所有者可以答复或拒绝自己的提问。
///
/// 路径参数不是会话或轮次，通用的资源归属中间件不会生效，因此这里显式校验。
/// `directory` 与列表接口使用同一个维度：客户端指明目录时，只能收口该目录下的
/// 提问，否则同一所有者在别的目录留下的卡片会被误关。
fn owned(
    service: &AskUserQuestionService,
    owner: &str,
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

/// 从请求扩展读取调用方。
///
/// 宿主中间件已经完成令牌校验与浏览器检查；启动器映射为问答记录的固定所有者，
/// 设备沿用令牌里的所有者。设备不要求是本机常驻客户端：问答接口与旧实现一样，
/// 任何持有对应读写作用域的设备都可以提交。
fn owner(principal: Option<Extension<RequestPrincipal>>) -> Option<String> {
    match principal.map(|Extension(principal)| principal) {
        Some(RequestPrincipal::Launcher) => Some("local-user".to_owned()),
        Some(RequestPrincipal::Device { owner_id }) => Some(owner_id),
        None => None,
    }
}

struct ReplyJson(QuestionReplyBody);

impl<S: Send + Sync> FromRequest<S> for ReplyJson {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<QuestionReplyBody>::from_request(request, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(error) => Err(json_error(error)),
        }
    }
}

/// 与 bootstrap 原来的 `WriteJson` 保持同样的解码错误：语义错误归一为 400，
/// 媒体类型与正文上限沿用 Axum 的状态码，详情固定，不回显客户端字段。
fn json_error(error: JsonRejection) -> Response {
    let status = match error.status() {
        StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
        status => status,
    };
    problem(status, "validation", "invalid JSON request body")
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
    let mut response = problem(
        StatusCode::UNAUTHORIZED,
        "permission_denied",
        "Bearer token required",
    );
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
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
        QuestionToolError::Store(QuestionStoreError::NotFound) => not_found(),
        // 存储暂时不可写：请求本身没有问题，提交仍然有效，客户端可以重试。
        QuestionToolError::Store(QuestionStoreError::Persistence) => unavailable(),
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

#[cfg(test)]
#[path = "../../tests/unit/http/tests.rs"]
mod tests;
