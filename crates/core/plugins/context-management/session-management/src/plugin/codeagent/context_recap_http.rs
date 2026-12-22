//! `context-recap` 的 HTTP 端点：`POST /api/v2/session/{sessionID}/recap`。
//!
//! 端点由 [`super::ContextRecapPlugin`] 在 `apply` 中经 `HttpServerService` 注册，随该插件的运行
//! 代次一起生效和退役；请求/响应 DTO 全部来自既有契约（`core_wire` 的
//! `SessionRecapBody` / `SessionRecapQuery` 与 `RecapResponse`），本模块不新增 DTO。
//!
//! # 版本分歧（v1|v2）
//!
//! 设计稿写的是 `POST /api/v1|v2/session/:sessionID/recap`，但本仓以
//! `crates/core/contracts/core-openapi` 契约为准：`src/v2/session/session_recap.rs` 定义了
//! `session.recap`（`POST /session/{sessionID}/recap`），而 `src/v1` 下**没有**这条路由。
//! 因此这里只注册 v2，不给 v1 补一条契约里不存在的端点；设计稿的 v1 部分按契约缺失去记。
//!
//! # 状态码口径
//!
//! | 状态 | 触发条件 | 响应体 |
//! | --- | --- | --- |
//! | 200 | 任何业务终态 | `RecapResponse`（`result` 判别 `ok` / `no-turn` / `api-error` / `aborted` / `failed`） |
//! | 400 | 会话 ID 不是 UUID 形状（与其它会话端点同口径） | `ApiError` 信封 |
//! | 409 | 同会话已有回顾在途（设计稿 DOF：同会话同时仅一个回顾在途） | `ApiError` 信封（`code = conflict`） |
//! | 500 | 不可归因的内部失败 | `ApiError` 信封；当前唯一的落点是 409 信封构造失败时的兜底 |
//!
//! 业务失败（轮次不足、模型 API 失败、中止、内部生成失败）都是 200 + `result` 判别值，与设计稿
//! 的响应表一致：它们不是"请求错误"。
//!
//! # 并发
//!
//! 凭证来自 [`ContextRecap::try_begin_recap`]：handler 在调用生成之前领取，生成结束（含失败与
//! 取消）后 drop 释放；拿不到凭证即 409。自动离场摘要共用同一份在途集合，因此手动与自动也不会
//! 重叠。

use std::io;
use std::time::Instant;

use agent_plugin_http::{
    ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Path, Query, StatusCode,
};
use context_management_contracts::context::context_recap::{
    ContextRecapApi, Language, RecapError, RecapTrigger,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::validate_session_id;
use core_contracts::SessionId;
use core_wire::requests::session::{
    SessionRecapBody, SessionRecapPath, SessionRecapQuery, SessionRecapRequestLanguage,
    SessionRecapRequestTrigger,
};
use core_wire::responses::session::{RecapResponse, RecapResponseLanguage, RecapResponseResult};

use crate::codeagent::context_recap::{ContextRecap, PromptLanguage};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_recap";

/// 端点路径：只注册 v2，理由见模块文档。
const RECAP_V2_PATH: &str = "/api/v2/session/{sessionID}/recap";

/// 把回顾端点注册到当前运行代次的 HTTP 路由上。
///
/// 传入业务实例而不是服务句柄：409 的单飞凭证（`try_begin_recap`）只在业务类型上，不与调用方
/// 契约混在一起；`ContextRecap` 的克隆共享同一份在途集合。
pub(super) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    recap: ContextRecap,
) -> io::Result<()> {
    // 会话服务是本插件的必选依赖：先按会话存在性给 404，再领取在途凭证。
    let sessions = ctx.get::<SessionService>().ok();
    http.register(ctx, Method::POST, RECAP_V2_PATH, {
        let recap = recap.clone();
        let sessions = sessions.clone();
        move |Path(SessionRecapPath { session_id }): Path<SessionRecapPath>,
              Query(query): Query<SessionRecapQuery>,
              Json(body): Json<SessionRecapBody>| {
            let recap = recap.clone();
            let sessions = sessions.clone();
            async move { post(recap, sessions, session_id, query, body).await }
        }
    })
}

/// 处理一次回顾请求：校验 → 确认会话存在 → 领取在途凭证 → 生成 → 按 `RecapError` 映射响应。
async fn post(
    recap: ContextRecap,
    sessions: Option<cordis_plugin_sdk::ServiceRef<SessionService>>,
    session_id: String,
    query: SessionRecapQuery,
    body: SessionRecapBody,
) -> Result<Json<RecapResponse>, ApiError> {
    let id = SessionId::from(session_id.clone());
    // 与会话端点一致：格式不对的会话 ID 是参数错误，不是"会话不存在"。
    validate_session_id(&id).map_err(|_| invalid_session_id())?;
    // 会话不存在时直接 404：此前无转录会回答 200 `result: "no-turn"`，客户端无法区分
    // 「会话 ID 写错」和「这条会话还没有可回顾的轮次」，而且白白占一次单飞凭证。
    if let Some(sessions) = sessions.as_ref() {
        let sid = id.clone();
        let exists = sessions
            .call_async(move |service, _| async move {
                if !service.api.session_exists(&sid).await? {
                    return Ok::<bool, context_management_contracts::session::SessionError>(false);
                }
                let _ = service.api.open_session(&sid, None, None).await;
                Ok(true)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(true);
        if !exists {
            return Err(ApiError::not_found(
                "session.not_found",
                "session not found",
            ));
        }
    }
    // `workspace` 是契约保留字段（工作区标识），本端点只按会话与 directory 覆写工作，不使用它。
    let SessionRecapQuery {
        directory,
        workspace: _workspace,
    } = query;
    let Some(guard) = recap.try_begin_recap(&id) else {
        agent_telemetry::event!(Info, "recap_conflict", session_id = id.as_str());
        tracing::info!(
            target: LOG_TARGET,
            session_id = id.as_str(),
            "recap_conflict"
        );
        return Err(conflict());
    };
    let operation_id = format!("recap-{}", uuid::Uuid::new_v4());
    let trigger = body.trigger.map(trigger_of);
    let language = body.language.map(language_of);
    // 响应要回带实际使用的语言：与生成内部走同一条优先级（调用方覆写 > 偏好语言 > 缺省中文）。
    let used_language = recap.resolve_language(&id, language.as_ref()).await;
    let started = Instant::now();
    let result = recap
        .generate_recap(
            &id,
            trigger,
            None,
            operation_id.clone(),
            language,
            directory,
        )
        .await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    // 生成已经结束，先释放在途凭证再组装响应：凭证不该覆盖序列化阶段。
    drop(guard);
    Ok(Json(response(
        &id,
        operation_id,
        used_language,
        elapsed_ms,
        result,
    )))
}

/// 请求体的 `trigger` → 业务枚举。
fn trigger_of(trigger: SessionRecapRequestTrigger) -> RecapTrigger {
    match trigger {
        SessionRecapRequestTrigger::Manual => RecapTrigger::Manual,
        SessionRecapRequestTrigger::Auto => RecapTrigger::Auto,
    }
}

/// 请求体的 `language` → 语言覆写；只切换提示词文案，输出恒为中文。
fn language_of(language: SessionRecapRequestLanguage) -> Language {
    Language(
        match language {
            SessionRecapRequestLanguage::Zh => "zh",
            SessionRecapRequestLanguage::En => "en",
        }
        .to_owned(),
    )
}

/// 实际使用的提示词语言 → 响应里的 `language`。
fn response_language(language: PromptLanguage) -> RecapResponseLanguage {
    match language {
        PromptLanguage::Chinese => RecapResponseLanguage::Zh,
        PromptLanguage::English => RecapResponseLanguage::En,
    }
}

/// 业务结果 → `RecapResponse`：`result` 是判别字段，业务失败也是 200。
fn response(
    session_id: &SessionId,
    operation_id: String,
    language: PromptLanguage,
    elapsed_ms: f64,
    result: Result<String, RecapError>,
) -> RecapResponse {
    let mut response = RecapResponse {
        result: RecapResponseResult::Ok,
        text: None,
        operation_id,
        session_id: session_id.as_str().to_owned(),
        // 模型由生成路径内部解析（模型目录的有效默认模型），`ContextRecapApi::generate_recap`
        // 的返回值里没有模型信息；契约允许缺省，因此不猜测名称。
        model: None,
        language: Some(Some(response_language(language))),
        duration_ms: Some(Some(elapsed_ms)),
        // 回顾调用没有回落模型用量（业务层只返回文本）；契约允许缺省，有来源后再填。
        token_usage: None,
    };
    match result {
        Ok(text) => {
            response.result = RecapResponseResult::Ok;
            response.text = Some(Some(text));
        }
        // no-turn 携带提示文案（轮次不足 / 磁盘路径无内容），按设计稿放在 `text`。
        Err(RecapError::NoTurn(text)) => {
            response.result = RecapResponseResult::NoTurn;
            response.text = Some(Some(text));
        }
        // 模型 API 失败：错误文案回给调用方，`result` 是 `api-error`。
        Err(RecapError::Api(text)) => {
            response.result = RecapResponseResult::ApiError;
            response.text = Some(Some(text));
        }
        // 中止不计失败，也没有文案。
        Err(RecapError::Aborted) => {
            response.result = RecapResponseResult::Aborted;
        }
        Err(RecapError::Failed) => {
            response.result = RecapResponseResult::Failed;
        }
    }
    response
}

/// 非法会话 ID：400。
fn invalid_session_id() -> ApiError {
    ApiError::invalid_request("session.invalid_request", "invalid session id")
}

/// 同会话已有回顾在途：409。
///
/// `ApiErrorCode::Conflict` 允许 409；信封构造失败是无状态码可用的兜底，落 500（当前不可达，
/// 保留为口径完整的唯一 500 路径）。
fn conflict() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        ApiErrorCode::Conflict,
        "a recap is already in progress for this session",
    )
    .map(|error| error.with_error_code("session.recap.conflict"))
    .unwrap_or_else(|_| ApiError::internal("recap conflict could not be reported"))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_recap/http.rs"]
mod tests;
