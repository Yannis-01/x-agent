//! `context` 插件发布的 HTTP 端点，按对外 API 设计实现：`/context` 统计入口。
//!
//! 端点由 [`crate::plugin::codeagent::context::ContextPlugin`] 在 `apply` 中经
//! `HttpServerService` 注册，随该插件的运行代次一起生效和退役。
//!
//! 会话上下文句柄、请求上下文组装与用量读取是进程内接口，经 `ContextService` 调用，不对外提供 HTTP。
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use context_management_contracts::context::context::{ContextData, ViewError};
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextService;
use core_contracts::{ModelRef, SessionId};
use context_management_contracts::validate_session_id;
use serde::Deserialize;
use std::{io, sync::Arc};

/// `GET /session/{sessionID}/context` 的 V1 与 V2 路径，处理相同。
const CONTEXT_V1: &str = "/api/v1/session/{session_id}/context";
const CONTEXT_V2: &str = "/api/v2/session/{session_id}/context";

/// `GET /session/{sessionID}/context` 的 query param；字段名与对外 API 一致，全部可选。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextQuery {
    directory: Option<String>,
    workspace: Option<String>,
}

/// 把上下文端点注册到当前运行代次的 HTTP 路由上。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    context: Arc<ContextService>,
) -> io::Result<()> {
    for path in [CONTEXT_V1, CONTEXT_V2] {
        http.register(ctx, Method::GET, path, {
            let context = Arc::clone(&context);
            move |Path(session_id): Path<String>, Query(_): Query<ContextQuery>| {
                let context = Arc::clone(&context);
                async move { get(&context, session_id).await }
            }
        })?;
    }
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
    let id = SessionId::from(session_id.clone());
    // 与会话端点一致：格式不对的会话 ID 是参数错误，不是"会话不存在"。
    validate_session_id(&id)
        .map_err(|_| ApiError::invalid_request("session.invalid_request", "invalid session id"))?;
    let data = context
        .api
        .analyze_context(&id, None, default_model())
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

/// 对外的 `/context` 响应，字段与 `core-openapi` 的 `SessionContextResponse` 一致。
///
/// 字段名按契约：`session_id`、`token_budget` 与 `apiUsage` 内部字段是 snake_case，其余是
/// camelCase——契约本身就是这样混排的，客户端按契约解码。
///
/// 没有数据来源的字段不输出，契约里它们都是可选：`compact`、`attachments`、`summary`（会话层
/// 的状态，context 插件拿不到）、`isAutoCompactEnabled`、`autoCompactBuffer`（`ContextData`
/// 没有对应值）。
fn response_json(session_id: &str, data: &ContextData) -> serde_json::Value {
    let usage: NormalizedTokenUsage = data.api_usage;
    let skill_tokens: u64 = data.skill_info.iter().map(|skill| skill.tokens).sum();
    serde_json::json!({
        "session_id": session_id,
        "token_budget": {
            "used": data.total_tokens,
            "available": data.max_tokens.saturating_sub(data.total_tokens),
            "percentage": data.percentage,
        },
        "totalTokens": data.total_tokens,
        "maxTokens": data.max_tokens,
        // 上下文窗口没有单独的原始值来源，按契约填同一个上限。
        "rawMaxTokens": data.max_tokens,
        "percentage": data.percentage,
        // 会话模型要从会话层取；该端点用计量占位模型解析窗口，响应里报占位名。
        "model": default_model().model_id,
        "categories": data.categories.iter().map(|item| serde_json::json!({
            "name": item.name,
            "tokens": item.tokens,
        })).collect::<Vec<_>>(),
        "memoryFiles": data.memory_files.iter().map(|file| serde_json::json!({
            "type": file.r#type,
            "path": file.path,
            "tokens": file.tokens,
        })).collect::<Vec<_>>(),
        "mcpTools": data.mcp_tools.iter().filter(|tool| tool.is_loaded).map(|tool| serde_json::json!({
            "name": tool.name,
            "tokens": tool.tokens,
        })).collect::<Vec<_>>(),
        "agents": data.agents.iter().map(|agent| serde_json::json!({
            "agentType": agent.agent_type,
            "tokens": agent.tokens,
        })).collect::<Vec<_>>(),
        "skills": {
            "tokens": skill_tokens,
            "skillCount": data.skill_info.len(),
        },
        "autoCompactThreshold": data.auto_compact_threshold,
        "messageBreakdown": {
            "toolCallTokens": data.message_breakdown.tool_call_tokens,
            "toolResultTokens": data.message_breakdown.tool_result_tokens,
            "attachmentTokens": data.message_breakdown.attachment_tokens,
            "assistantMessageTokens": data.message_breakdown.assistant_message_tokens,
            "userMessageTokens": data.message_breakdown.user_message_tokens,
        },
        "apiUsage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cache_creation_input_tokens": usage.cache_creation_input_tokens,
            "cache_read_input_tokens": usage.cache_read_input_tokens,
        },
    })
}
