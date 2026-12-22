//! `context-btw` 的 HTTP 端点：`POST /api/v2/session/{sessionID}/side-question`。
//!
//! 端点由 [`super::ContextBtwPlugin`] 在 `apply` 中经 `HttpServerService` 注册，随该插件的运行
//! 代次一起生效和退役；请求/响应 DTO 全部来自既有契约（`core_wire` 的
//! `SessionSideQuestionBody` / `SideQuestionResponse` 与 `core-openapi` 的 `session.side_question`），
//! 本模块不新增 DTO。
//!
//! # 版本分歧（v1|v2）
//!
//! 设计稿写的是 `POST /api/v1|v2/session/:sessionID/side-question`，但本仓以 `core-openapi`
//! 契约为准：`src/v2/session/session_side_question.rs` 定义了 `session.side_question`，而
//! `src/v1` 下没有这条路由。因此只注册 v2，不给 v1 补一条契约里不存在的端点。
//!
//! # 状态码口径
//!
//! | 状态 | 触发条件 | 响应体 |
//! | --- | --- | --- |
//! | 200 | 任何业务终态 | `SideQuestionResponse`（`result` 判别 `ok` / `api-error` / `no-response`） |
//! | 400 | 会话 ID 不是 UUID 形状；`question` 去空白后为空 | `ApiError` 信封 |
//! | 404 | 会话未在上下文服务登记（或上下文服务缺席） | `ApiError` 信封 |
//! | 500 | 不可归因的内部失败 | `ApiError` 信封；当前唯一的落点是 404 信封构造失败时的兜底 |
//!
//! 业务失败（API 失败、无回复）都是 200 + `result` 判别值：它们不是"请求错误"，与设计稿的响应
//! 表一致。`response` 是契约的可空语义（`Option<Option<String>>`）：`ok` 时给文本，业务失败时
//! 省略；`usage` 只在 `ok` 时携带。
//!
//! AR-BTW-06（`:1213`）的 `sideQuestionCache` 由端点在进入旁路执行前经
//! `prepare_btw_call` 清空：缓存只在同一次调用内生效，重复请求会按设计重新调用模型；
//! 用例 `sr.session-btw.side-question.006` 的「组件重挂载恢复响应」由消费方持有响应完成，
//! 服务端不跨调用缓存。

use std::io;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::context::context_btw::{BtwError, BtwReply, ContextBtwApi};
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::validate_session_id;
use cordis_plugin_sdk::PluginRunContext;
use cordis_plugin_sdk::ServiceRef;
use core_contracts::SessionId;
use core_wire::requests::session::{SessionSideQuestionBody, SessionSideQuestionPath};
use core_wire::responses::session::{
    SideQuestionResponse, SideQuestionResponseResult, SideQuestionUsage,
};

use crate::codeagent::context_btw::{BtwFailure, ContextBtw};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_btw";

/// 端点路径：只注册 v2，理由见模块文档。
const SIDE_QUESTION_V2_PATH: &str = "/api/v2/session/{sessionID}/side-question";

/// 把旁路提问端点注册到当前运行代次的 HTTP 路由上。
///
/// 传入业务实例而不是服务句柄：端点要的是「装配 + 调用」这一整条路径，而服务只暴露契约方法。
pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    btw: ContextBtw,
) -> io::Result<()> {
    http.register(ctx, Method::POST, SIDE_QUESTION_V2_PATH, {
        let sessions = ctx.get::<SessionService>().ok();
        move |Path(SessionSideQuestionPath { session_id }): Path<SessionSideQuestionPath>,
              Json(body): Json<SessionSideQuestionBody>| {
            let btw = btw.clone();
            let sessions = sessions.clone();
            async move { post(btw, sessions, session_id, body).await }
        }
    })
}

/// 处理一次旁路提问：校验 → 装配并调用 → 按失败类型映射响应。
async fn post(
    btw: ContextBtw,
    sessions: Option<ServiceRef<SessionService>>,
    session_id: String,
    body: SessionSideQuestionBody,
) -> Result<Json<SideQuestionResponse>, ApiError> {
    let id = SessionId::from(session_id);
    // 与会话端点一致：格式不对的会话 ID 是参数错误，不是"会话不存在"。
    validate_session_id(&id).map_err(|_| invalid_session_id())?;
    // 契约的 `question` 要求至少一个字符；全空白同样没有提问内容，按参数非法拒绝，不消耗模型。
    if body.question.trim().is_empty() {
        return Err(ApiError::validation_error(
            "session.invalid_request",
            "question",
            "question must not be empty",
            &[],
        ));
    }
    // 先确认会话存在再执行预处理：未知会话返回 404，不递增 btwUseCount、不清缓存。
    let Some(sessions) = sessions else {
        return Err(session_unavailable());
    };
    let sid = id.clone();
    let exists = sessions
        .call_async(move |service, _| async move { service.api.session_exists(&sid).await })
        .await
        .map_err(|_| ApiError::internal("session read failed"))?
        .map_err(|_| ApiError::internal("session read failed"))?;
    if !exists {
        return Err(session_unavailable());
    }
    // 命令预处理在进入旁路执行前调用（设计 3.1.6.6 + AR-BTW-06/07）：清本会话的
    // `sideQuestionCache`、递增 `btwUseCount`。空问题在上面已按参数非法拦下，不计入使用次数。
    // `BtwCallContext.question` 当前恒为 `None`（契约签名缺 `question` 入参，BLOCKED(design)），
    // 因此这里只取副作用，不据此判定参数是否有效。
    let _prepared = btw.prepare_btw_call(&id);
    let started = std::time::Instant::now();
    match btw.ask(&id, &body.question).await {
        Ok(reply) => Ok(Json(ok_response(&id, reply))),
        Err(BtwFailure::SessionUnavailable) => Err(session_unavailable()),
        Err(BtwFailure::Btw(error)) => {
            agent_telemetry::event!(
                Debug,
                "side_question_finished_without_text",
                session_id = id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = id.as_str(),
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0_f64,
                "side_question_finished_without_text"
            );
            Ok(Json(error_response(&id, error)))
        }
    }
}

/// `ok` 终态：回答文本 + 本次用量。
fn ok_response(session_id: &SessionId, reply: BtwReply) -> SideQuestionResponse {
    SideQuestionResponse {
        result: SideQuestionResponseResult::Ok,
        response: Some(Some(reply.response)),
        session_id: session_id.as_str().to_owned(),
        usage: Some(Some(usage_of(reply.usage))),
    }
}

/// 契约用浮点数承载 token 用量，这里逐字段搬运。
fn usage_of(usage: NormalizedTokenUsage) -> SideQuestionUsage {
    SideQuestionUsage {
        input_tokens: usage.input_tokens as f64,
        output_tokens: usage.output_tokens as f64,
        cache_read_input_tokens: usage.cache_read_input_tokens as f64,
        cache_creation_input_tokens: usage.cache_creation_input_tokens as f64,
    }
}

/// 业务失败终态：`api-error` 透出错误文案，`no-response` 不给文案也不给用量。
fn error_response(session_id: &SessionId, error: BtwError) -> SideQuestionResponse {
    let (result, response) = match error {
        BtwError::Api(text) => (SideQuestionResponseResult::ApiError, Some(Some(text))),
        BtwError::NoResponse => (SideQuestionResponseResult::NoResponse, None),
    };
    SideQuestionResponse {
        result,
        response,
        session_id: session_id.as_str().to_owned(),
        usage: None,
    }
}

/// 非法会话 ID：400。
fn invalid_session_id() -> ApiError {
    ApiError::invalid_request("session.invalid_request", "invalid session id")
}

/// 会话未在上下文服务登记：404。
///
/// 错误码与会话端点同口径（`session.not_found`）；信封构造失败是无状态码可用的兜底，落 500
/// （当前不可达，保留为口径完整的唯一 500 路径）。
fn session_unavailable() -> ApiError {
    ApiError::not_found("session.not_found", "session not found")
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_btw/http.rs"]
mod tests;
