//! `context` 插件发布的 HTTP 端点，按对外 API 设计实现：`/context` 统计入口。
//!
//! 端点由 [`crate::plugin::codeagent::context::ContextPlugin`] 在 `apply` 中经
//! `HttpServerService` 注册，随该插件的运行代次一起生效和退役。
//!
//! 会话上下文句柄、请求上下文组装与用量读取是进程内接口，经 `ContextService` 调用，不对外提供 HTTP。
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::context::context::{ContextData, ViewError};
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextService;
use core_contracts::{ModelRef, SessionId};
use std::{io, sync::Arc};

const CONTEXT: &str = "/api/v1/session/{session_id}/context";

/// 把上下文端点注册到当前运行代次的 HTTP 路由上。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    context: Arc<ContextService>,
) -> io::Result<()> {
    http.register(
        ctx,
        Method::GET,
        CONTEXT,
        {
            let context = Arc::clone(&context);
            move |Path(session_id): Path<String>| {
                let context = Arc::clone(&context);
                async move { get(&context, session_id).await }
            }
        },
    )?;
    Ok(())
}

/// 计量需要一个模型来解析有效的上下文窗口；`/context` 不指定模型时使用这个占位模型。
fn default_model() -> ModelRef {
    ModelRef {
        provider_id: "context".to_owned(),
        model_id: "context".to_owned(),
    }
}

async fn get(
    context: &ContextService,
    session_id: String,
) -> Result<Json<serde_json::Value>, ApiError> {
    let data = context
        .api
        .analyze_context(&SessionId::from(session_id.clone()), None, default_model())
        .await
        .map_err(view_error)?;
    Ok(Json(response_json(&session_id, &data)))
}

fn view_error(error: ViewError) -> ApiError {
    match error {
        ViewError::SessionAlreadyExists => {
            ApiError::invalid_request("session.invalid_request", "session already exists")
        }
        ViewError::SessionNotFound => ApiError::not_found("session.not_found", "session not found"),
        ViewError::InvalidRevision => {
            ApiError::invalid_request("session.invalid_request", "invalid revision")
        }
        ViewError::Internal(detail) => ApiError::internal(detail),
    }
}

/// 对外的 `/context` 响应。`tokenBudget` 由总量、上限与占比重组。
///
/// 有两个字段暂不输出，等对应的数据来源可用后再补：`compact` 来自会话层的压缩状态，context
/// 插件拿不到；`isAutoCompactEnabled` 在 `ContextData` 里没有对应的数据。
fn response_json(session_id: &str, data: &ContextData) -> serde_json::Value {
    let usage: NormalizedTokenUsage = data.api_usage;
    serde_json::json!({
        "sessionId": session_id,
        "tokenBudget": {
            "used": data.total_tokens,
            "available": data.max_tokens.saturating_sub(data.total_tokens),
            "percentage": data.percentage,
        },
        "totalTokens": data.total_tokens,
        "maxTokens": data.max_tokens,
        "percentage": data.percentage,
        "categories": data.categories.iter().map(|item| serde_json::json!({
            "name": item.name,
            "tokens": item.tokens,
        })).collect::<Vec<_>>(),
        "memoryFiles": data.memory_files,
        "mcpTools": data.mcp_tools.iter().filter(|tool| tool.is_loaded).collect::<Vec<_>>(),
        "agents": data.agents,
        "skills": data.skill_info,
        "autoCompactThreshold": data.auto_compact_threshold,
        "messageBreakdown": data.message_breakdown,
        "apiUsage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cache_creation_input_tokens": usage.cache_creation_input_tokens,
            "cache_read_input_tokens": usage.cache_read_input_tokens,
        },
    })
}
