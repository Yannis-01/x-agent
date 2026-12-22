//! `context` 插件发布的 HTTP 端点，按对外 API 设计实现：`/context` 统计入口。
//!
//! 端点由 [`crate::plugin::codeagent::context::ContextPlugin`] 在 `apply` 中经
//! `HttpServerService` 注册，随该插件的运行代次一起生效和退役。
//!
//! 会话上下文句柄、请求上下文组装与用量读取是进程内接口，经 `ContextService` 调用，不对外提供 HTTP。
//! 错误统一使用 `ApiError` 信封：参数非法 400，其余 500；不存在的会话返回默认上下文 200。

use crate::codeagent::context_token_meter::BreakdownByType;
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use context_management_contracts::context::context::{ContextData, ViewError};
use context_management_contracts::context::service::{ContextQueryResultEvent, ContextService};
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, SessionError};
use context_management_contracts::validate_session_id;
use core_contracts::{ModelRef, SessionId};
use core_wire::requests::session::{SessionContextPath, SessionContextQuery};
use core_wire::responses::session::{
    SessionContextAttachment, SessionContextCompact, SessionContextResponse200,
    SessionContextResponseAgentsItem as Agent, SessionContextResponseApiUsage as ApiUsage,
    SessionContextResponseCategoriesItem as Category,
    SessionContextResponseMcpToolsItem as McpTool,
    SessionContextResponseMemoryFilesItem as MemoryFile,
    SessionContextResponseMessageBreakdown as MessageBreakdown,
    SessionContextResponseMessageBreakdownAttachmentsByTypeItem as AttachmentUsage,
    SessionContextResponseMessageBreakdownToolCallsByTypeItem as ToolUsage,
    SessionContextResponseSkills as Skills, SessionContextTokenBudget,
};
use serde_json::Value;
use std::{io, sync::Arc};

/// `GET /session/{sessionID}/context` 的 V1 与 V2 路径，处理相同。
const CONTEXT_V1: &str = "/api/v1/session/{sessionID}/context";
const CONTEXT_V2: &str = "/api/v2/session/{sessionID}/context";

/// 把上下文端点注册到当前运行代次的 HTTP 路由上。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    context: Arc<ContextService>,
    breakdown: Arc<crate::codeagent::context::Context>,
    root: cordis_plugin_sdk::Context,
    session: Option<Arc<SessionService>>,
) -> io::Result<()> {
    for path in [CONTEXT_V1, CONTEXT_V2] {
        http.register(ctx, Method::GET, path, {
            let context = Arc::clone(&context);
            let breakdown = Arc::clone(&breakdown);
            let root = root.clone();
            let session = session.clone();
            move |Path(SessionContextPath { session_id }): Path<SessionContextPath>,
                  Query(_): Query<SessionContextQuery>| {
                let context = Arc::clone(&context);
                let breakdown = Arc::clone(&breakdown);
                let root = root.clone();
                let session = session.clone();
                async move {
                    // 窗口与用量必须按会话当前模型解析，否则会落到占位模型上。
                    let model = crate::codeagent::model_service::session_model_or_transcript(
                        &root,
                        &SessionId::from(session_id.clone()),
                    )
                    .await
                    .unwrap_or_else(default_model);
                    get(
                        &context,
                        Some(&breakdown),
                        &root,
                        session.as_ref(),
                        session_id,
                        model,
                    )
                    .await
                }
            }
        })?;
    }
    Ok(())
}

/// 计量需要一个模型来解析有效的上下文窗口；会话模型不可得时才用这个占位模型。
fn default_model() -> ModelRef {
    ModelRef {
        provider_id: Some("context".to_owned()),
        model_id: "context".to_owned(),
    }
}

/// 确保会话的上下文已打开：已登记的上下文直接复用；未登记时经 `create_session_context`
/// 打开，由它加载会话并登记上下文。调用方已确认会话存在，查询不会新建会话。
async fn ensure_context_open(
    context: &ContextService,
    session: Option<&Arc<SessionService>>,
    id: &SessionId,
) -> Result<(), ApiError> {
    if context
        .api
        .get_session_context(id)
        .await
        .map_err(view_error)?
        .is_some()
    {
        return Ok(());
    }
    let Some(session) = session else {
        // 没有会话服务时无法确认会话是否存在：交给统计按会话不存在处理。
        return Ok(());
    };
    session
        .api
        .open_session(id, None, None)
        .await
        .map_err(session_error)?;
    match context.api.create_session_context(id).await {
        // 并发请求已抢先打开：上下文已就绪。
        Err(ViewError::SessionAlreadyExists) => Ok(()),
        result => result.map(|_| ()).map_err(view_error),
    }
}

/// 会话服务的错误信封：会话不存在 404，其余 500。
fn session_error(error: SessionError) -> ApiError {
    match error {
        SessionError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        error => ApiError::internal(format!("{error:?}")),
    }
}

async fn get(
    context: &ContextService,
    breakdown: Option<&crate::codeagent::context::Context>,
    root: &cordis_plugin_sdk::Context,
    session: Option<&Arc<SessionService>>,
    session_id: String,
    model: ModelRef,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = SessionId::from(session_id.clone());
    // 与会话端点一致：格式不对的会话 ID 是参数错误，不是"会话不存在"。
    validate_session_id(&id)
        .map_err(|_| ApiError::invalid_request("session.invalid_request", "invalid session id"))?;
    // 查询不能产生副作用：不存在的会话直接返回默认上下文，不打开也不新建上下文。
    if let Some(session) = session {
        let exists = session
            .api
            .session_exists(&id)
            .await
            .map_err(session_error)?;
        if !exists {
            return Ok(Json(inactive_context(session_id)));
        }
    }
    // 会话的上下文尚未打开时（服务重启或会话被回收后）先打开，再统计。
    ensure_context_open(context, session, &id).await?;
    let data = context
        .api
        .analyze_context(&id, None, model.clone())
        .await
        .map_err(view_error)?;
    // 按类型明细（工具名 / 附件类型）是本地扩展口径，取不到时给空数组。
    let by_type = breakdown
        .and_then(|breakdown| breakdown.breakdown_by_type(&id, &model).ok())
        .unwrap_or_default();
    let mut body = context_json(session_id, model, &data, &by_type);
    // 按原顺序追加转录字段；读到空转录时附件是空数组，读取失败则省略。
    if let Some(view) = session.and_then(|session| session.api.get_session_messages(&id, None).ok())
    {
        if let Some(summary) = last_compact_summary(&view.messages) {
            body["summary"] = summary.into();
        }
        if let Some(timestamp) = last_compacted_at(&view.messages) {
            body["compact"] = serde_json::json!(SessionContextCompact {
                last_compacted_at: Some(timestamp),
                available: None,
                reason: None,
            });
        }
        body["attachments"] = serde_json::json!(attachment_entries(&view.messages));
    }
    Ok(Json(dispatch_query_waterfall(root, body).await))
}

/// 不存在会话的默认上下文：只有契约固定字段，不含任何实际用量。
fn inactive_context(session_id: String) -> Value {
    serde_json::json!({
        "session_id": session_id,
        "token_budget": {
            "used": 0,
            "available": 0,
            "percentage": 0,
        },
        "summary": "Session not active",
        "attachments": [],
    })
}

/// 最近一次压缩的时间：压缩边界消息自带写入时间（RFC 3339）。
fn last_compacted_at(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|message| {
            matches!(message, Message::CompactBoundary(_)) && !message.head().timestamp.is_empty()
        })
        .map(|message| message.head().timestamp.clone())
}

/// 最后一段压缩摘要的正文：摘要消息是 `isCompactSummary` 标记的用户消息。
fn last_compact_summary(messages: &[Message]) -> Option<String> {
    let summary = messages.iter().rev().find(|message| {
        !matches!(message, Message::CompactBoundary(_))
            && message
                .head()
                .meta
                .get("isCompactSummary")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
    })?;
    let text: String = summary
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// 转录中的附件消息 → 契约里的 `{type, path?, uri?}` 清单：`type` 取附件的提供方类型，
/// `path` 与 `uri` 取自附件元数据里的同名字段。
fn attachment_entries(messages: &[Message]) -> Vec<SessionContextAttachment> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(body) => Some(body),
            _ => None,
        })
        .map(|body| SessionContextAttachment {
            field_type: body.subtype.clone(),
            path: body
                .content
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_owned),
            uri: body
                .content
                .get("uri")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
        .collect()
}

/// 派发 `post/context/query` waterfall：订阅方（如 compact-auto）补齐自己负责的字段。
///
/// 没有订阅方时原样返回；分发失败只留痕，不影响这次查询的结果。
async fn dispatch_query_waterfall(
    root: &cordis_plugin_sdk::Context,
    body: serde_json::Value,
) -> serde_json::Value {
    let terminal_body = body.clone();
    match root
        .waterfall::<ContextQueryResultEvent, _, _>(body, move |body| async move { Ok(body) })
        .await
    {
        Ok(body) => body,
        Err(_) => {
            agent_telemetry::event!(Warn, "context_query_waterfall_failed");
            tracing::warn!(
                target: "codeagent_context",
                { "error.type" = "waterfall" },
                "context_query_waterfall_failed"
            );
            terminal_body
        }
    }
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

/// v1、v2 共用同一份 SDK 契约。压缩插件在 post/context/query 补充阈值和可用状态。
fn context_json(
    session_id: String,
    model: ModelRef,
    data: &ContextData,
    by_type: &BreakdownByType,
) -> Value {
    let usage = data.api_usage;
    let breakdown = &data.message_breakdown;
    let skill_tokens: u64 = data.skill_info.iter().map(|skill| skill.tokens).sum();
    let response = SessionContextResponse200 {
        session_id: Some(session_id),
        token_budget: Some(SessionContextTokenBudget {
            used: Some(data.total_tokens as f64),
            available: Some(data.max_tokens.saturating_sub(data.total_tokens) as f64),
            percentage: Some(data.percentage.into()),
        }),
        total_tokens: Some(data.total_tokens as f64),
        max_tokens: Some(data.max_tokens as f64),
        raw_max_tokens: Some(data.max_tokens as f64),
        percentage: Some(data.percentage.into()),
        model: Some(model.model_id),
        categories: Some(
            data.categories
                .iter()
                .map(|item| Category {
                    name: item.name.clone(),
                    tokens: item.tokens as f64,
                })
                .collect(),
        ),
        memory_files: Some(
            data.memory_files
                .iter()
                .map(|file| MemoryFile {
                    field_type: file.r#type.clone(),
                    path: file.path.clone(),
                    tokens: file.tokens as f64,
                })
                .collect(),
        ),
        mcp_tools: Some(
            data.mcp_tools
                .iter()
                .filter(|tool| tool.is_loaded)
                .map(|tool| McpTool {
                    name: tool.name.clone(),
                    tokens: tool.tokens as f64,
                })
                .collect(),
        ),
        agents: Some(
            data.agents
                .iter()
                .map(|agent| Agent {
                    agent_type: agent.agent_type.clone(),
                    tokens: agent.tokens as f64,
                })
                .collect(),
        ),
        skills: Some(Some(Skills {
            tokens: skill_tokens as f64,
            skill_count: data.skill_info.len() as f64,
        })),
        // 未提供阈值时保留显式 null。
        auto_compact_threshold: Some(data.auto_compact_threshold.map(|n| n as f64)),
        auto_compact_buffer: None,
        is_auto_compact_enabled: None,
        compact: None,
        summary: None,
        attachments: None,
        message_breakdown: Some(Some(MessageBreakdown {
            tool_call_tokens: breakdown.tool_call_tokens as f64,
            tool_result_tokens: breakdown.tool_result_tokens as f64,
            attachment_tokens: breakdown.attachment_tokens as f64,
            assistant_message_tokens: breakdown.assistant_message_tokens as f64,
            user_message_tokens: breakdown.user_message_tokens as f64,
            tool_calls_by_type: Some(
                by_type
                    .tool_calls
                    .iter()
                    .map(|item| ToolUsage {
                        name: item.name.clone(),
                        call_tokens: item.call_tokens as f64,
                        result_tokens: item.result_tokens as f64,
                    })
                    .collect(),
            ),
            attachments_by_type: Some(
                by_type
                    .attachments
                    .iter()
                    .map(|item| AttachmentUsage {
                        name: item.name.clone(),
                        tokens: item.tokens as f64,
                    })
                    .collect(),
            ),
        })),
        api_usage: Some(Some(ApiUsage {
            input_tokens: usage.input_tokens as f64,
            output_tokens: usage.output_tokens as f64,
            cache_creation_input_tokens: usage.cache_creation_input_tokens as f64,
            cache_read_input_tokens: usage.cache_read_input_tokens as f64,
        })),
    };
    // SDK 数值是 f64，compact-auto 按 u64 读取 maxTokens。派发前用原始整数还原计数，
    // 避免大于 2^53 的值经过浮点往返后失真。订阅方补充的字段不再经过转换。
    let mut body = serde_json::json!(response);
    body["totalTokens"] = data.total_tokens.into();
    body["maxTokens"] = data.max_tokens.into();
    body["rawMaxTokens"] = data.max_tokens.into();
    body["percentage"] = data.percentage.into();
    body["token_budget"]["used"] = data.total_tokens.into();
    body["token_budget"]["available"] = data.max_tokens.saturating_sub(data.total_tokens).into();
    body["token_budget"]["percentage"] = data.percentage.into();
    if let Some(n) = data.auto_compact_threshold {
        body["autoCompactThreshold"] = n.into();
    }
    for (i, item) in data.categories.iter().enumerate() {
        body["categories"][i]["tokens"] = item.tokens.into();
    }
    for (i, file) in data.memory_files.iter().enumerate() {
        body["memoryFiles"][i]["tokens"] = file.tokens.into();
    }
    for (i, tool) in data
        .mcp_tools
        .iter()
        .filter(|tool| tool.is_loaded)
        .enumerate()
    {
        body["mcpTools"][i]["tokens"] = tool.tokens.into();
    }
    for (i, agent) in data.agents.iter().enumerate() {
        body["agents"][i]["tokens"] = agent.tokens.into();
    }
    body["skills"]["tokens"] = skill_tokens.into();
    body["skills"]["skillCount"] = data.skill_info.len().into();
    let counts = &mut body["messageBreakdown"];
    counts["toolCallTokens"] = breakdown.tool_call_tokens.into();
    counts["toolResultTokens"] = breakdown.tool_result_tokens.into();
    counts["attachmentTokens"] = breakdown.attachment_tokens.into();
    counts["assistantMessageTokens"] = breakdown.assistant_message_tokens.into();
    counts["userMessageTokens"] = breakdown.user_message_tokens.into();
    for (i, item) in by_type.tool_calls.iter().enumerate() {
        counts["toolCallsByType"][i]["callTokens"] = item.call_tokens.into();
        counts["toolCallsByType"][i]["resultTokens"] = item.result_tokens.into();
    }
    for (i, item) in by_type.attachments.iter().enumerate() {
        counts["attachmentsByType"][i]["tokens"] = item.tokens.into();
    }
    body["apiUsage"] = serde_json::json!(usage);
    body
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/http.rs"]
mod tests;
