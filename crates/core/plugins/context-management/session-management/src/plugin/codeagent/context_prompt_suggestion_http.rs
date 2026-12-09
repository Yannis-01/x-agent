//! `context-prompt-suggestion` 的 HTTP 端点：`POST /api/v2/session/{session_id}/suggestion`。
//!
//! 由 [`super::ContextPromptSuggestionPlugin`] 在 `apply` 中经 `HttpServerService` 注册，随插件
//! 的运行代次一起生效和退役。契约见 `core-openapi` 的 `session.suggestion`
//! （`RequestType::Void`，路径参数 `SessionSuggestionPath`，响应 `SuggestionResponse`），
//! **只在 v2 注册**：v1 没有这条路由。
//!
//! # 映射表
//!
//! | 情形 | 原因码 | HTTP | 响应体 |
//! |---|---|---|---|
//! | 生成成功 | — | 200 | `suggestion` / `prompt_id` / `generation_request_id` 三字段原样 |
//! | 门控未过 | `disabled`、`early_conversation`、`last_response_error`、`cache_cold`、`plan_mode`、`aborted`、`no_context` | 200 | 三字段全 `null` |
//! | 质量过滤命中 | 13 项过滤原因码（`empty`、`done`、`meta_text` …） | 200 | 三字段全 `null` |
//! | LLM API 失败 | `model_unavailable`、`model_failed`、`model_timeout`、`no_text` | 200 | 三字段全 `null` |
//! | 会话 ID 格式非法 | — | 400 | `ApiError::invalid_request` |
//! | 会话读取失败 | `session_state_error` | 200 | 三字段全 `null` |
//! | 其它未分类失败（防御性） | 其它 | 200 | 三字段全 `null` |
//!
//! 除参数非法外一律 200 全 null，与设计稿一致：建议是旁路增强，任何失败（门控未过、过滤命中、
//! 上游模型失败、会话状态异常）都只是「本轮没有建议」，客户端下次请求会重新走门控；把内部故障
//! 暴露成 5xx 会让客户端把可选功能当成服务不可用。失败原因只进日志。
//!
//! 原因码只进日志（`suggestion_suppressed` / `suggestion_request_failed`），不进响应体：
//! 响应体是面向客户端的稳定契约，`ApiError` 的 detail 也不携带内部原因码。

use std::io;
use std::sync::Arc;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::context::context_prompt_suggestion::SuggestionError;
use context_management_contracts::context::service::ContextPromptSuggestionService;
use context_management_contracts::validate_session_id;
use core_contracts::SessionId;
use core_wire::responses::session::SuggestionResponse;

use crate::codeagent::context_prompt_suggestion::is_suppressed_reason;

/// 日志 target，与业务模块一致。
const LOG_TARGET: &str = "codeagent_context_prompt_suggestion";

/// `POST /session/{sessionID}/suggestion`：v2 唯一，v1 没有这条路由。
const SUGGESTION_V2_PATH: &str = "/api/v2/session/{session_id}/suggestion";

/// 把建议端点注册到当前运行代次的 HTTP 路由上。
pub(super) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    suggestion: Arc<ContextPromptSuggestionService>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, SUGGESTION_V2_PATH, {
        let suggestion = Arc::clone(&suggestion);
        move |Path(session_id): Path<String>| {
            let suggestion = Arc::clone(&suggestion);
            async move { suggest(suggestion, session_id).await }
        }
    })
}

/// 处理一次建议请求：先校验路径参数，再按原因语义映射业务结果。
///
/// `signal` 传 `None`：HTTP 断开时由宿主框架取消请求任务，插件不需要自带取消令牌。
async fn suggest(
    service: Arc<ContextPromptSuggestionService>,
    session_id: String,
) -> Result<Json<SuggestionResponse>, ApiError> {
    let id = SessionId::from(session_id);
    // 与会话端点一致：格式不对的会话 ID 是参数错误，不是"会话不存在"。
    validate_session_id(&id)
        .map_err(|_| ApiError::invalid_request("session.invalid_request", "invalid session id"))?;
    match service.api.suggest_next(&id, None).await {
        Ok(suggestion) => Ok(Json(SuggestionResponse {
            suggestion: Some(suggestion.text),
            prompt_id: suggestion.prompt_id,
            generation_request_id: suggestion.generation_request_id,
        })),
        // 门控未过、过滤命中、LLM 失败：设计稿的「200 全 null」。
        Err(SuggestionError(reason)) if is_suppressed_reason(&reason) => {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = id.as_str(),
                reason,
                "suggestion_suppressed"
            );
            Ok(Json(null_response()))
        }
        // 会话读取失败与未分类原因码：同样是「本轮没有建议」，按设计稿 200 全 null。
        // 系统错误用 warn 记录，便于与门控抑制（debug）区分。
        Err(SuggestionError(reason)) => {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = id.as_str(),
                reason,
                "suggestion_request_failed"
            );
            Ok(Json(null_response()))
        }
    }
}

/// 全 null 的建议响应：表示本轮没有建议（门控未过、过滤命中或 LLM 失败）。
fn null_response() -> SuggestionResponse {
    SuggestionResponse {
        suggestion: None,
        prompt_id: None,
        generation_request_id: None,
    }
}
