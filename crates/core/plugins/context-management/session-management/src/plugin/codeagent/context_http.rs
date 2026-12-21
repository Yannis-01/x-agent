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
use context_management_contracts::context::service::{ContextQueryResultEvent, ContextService};
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, SessionError};
use context_management_contracts::validate_session_id;
use core_contracts::{ModelRef, SessionId};
use core_wire::requests::session::SessionContextPath;
use serde::Deserialize;
use std::{io, sync::Arc};

/// `GET /session/{sessionID}/context` 的 V1 与 V2 路径，处理相同。
const CONTEXT_V1: &str = "/api/v1/session/{sessionID}/context";
const CONTEXT_V2: &str = "/api/v2/session/{sessionID}/context";

/// `GET /session/{sessionID}/context` 的 query param；字段名与对外 API 一致，全部可选。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextQuery {
    // 上游会带这两个参数，本端点按会话 ID 计量，暂不消费。
    #[allow(dead_code)]
    directory: Option<String>,
    #[allow(dead_code)]
    workspace: Option<String>,
}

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
                  Query(_): Query<ContextQuery>| {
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
/// 打开，由它加载会话并登记上下文。
///
/// 只对已存在的会话打开：`create_session_context` 对不存在的会话会新建，而查询不能产生这个
/// 副作用，所以先打开会话确认它存在；不存在的会话仍按会话不存在返回。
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
    let mut body = response_json(&session_id, &model, &data, &by_type);
    // 会话层的两个字段：最后一段压缩摘要，以及落在转录里的附件清单。
    if let Some(view) = session.and_then(|session| session.api.get_session_messages(&id, None).ok())
    {
        if let Some(summary) = last_compact_summary(&view.messages) {
            body["summary"] = serde_json::Value::from(summary);
        }
        if let Some(compacted_at) = last_compacted_at(&view.messages) {
            let mut compact = body
                .get("compact")
                .cloned()
                .filter(serde_json::Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}));
            compact["last_compacted_at"] = serde_json::Value::from(compacted_at);
            body["compact"] = compact;
        }
        // 附件是数组型字段：没有附件时给空数组，保持键一直在。
        body["attachments"] = serde_json::Value::Array(attachment_entries(&view.messages));
    }
    Ok(Json(dispatch_query_waterfall(root, body).await))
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
fn attachment_entries(messages: &[Message]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(body) => Some(body),
            _ => None,
        })
        .map(|body| {
            let mut entry = serde_json::Map::new();
            entry.insert(
                "type".to_owned(),
                serde_json::Value::from(body.subtype.clone()),
            );
            for key in ["path", "uri"] {
                if let Some(field) = body.content.get(key).and_then(serde_json::Value::as_str) {
                    entry.insert(key.to_owned(), serde_json::Value::from(field));
                }
            }
            serde_json::Value::Object(entry)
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
        Err(error) => {
            tracing::warn!(
                target: "codeagent_context",
                error = ?error,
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

/// 对外的 `/context` 响应，字段与 `core-openapi` 的 `SessionContextResponse` 一致。
///
/// 字段名按契约：`session_id`、`token_budget` 与 `apiUsage` 内部字段是 snake_case，其余是
/// camelCase——契约本身就是这样混排的，客户端按契约解码。
///
/// 会话层的字段由调用方补齐：`summary`、`attachments` 由 `get` 从会话视图补，
/// `autoCompactThreshold`/`autoCompactBuffer`/`isAutoCompactEnabled`/`compact` 由
/// compact-auto 经 `post/context/query` waterfall 补。
fn response_json(
    session_id: &str,
    model: &ModelRef,
    data: &ContextData,
    by_type: &crate::codeagent::context_token_meter::BreakdownByType,
) -> serde_json::Value {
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
        "model": model.model_id,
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
            // 与上面五个汇总值同源：按工具名 / 附件类型拆开的明细。
            "toolCallsByType": by_type.tool_calls.iter().map(|item| serde_json::json!({
                "name": item.name,
                "callTokens": item.call_tokens,
                "resultTokens": item.result_tokens,
            })).collect::<Vec<_>>(),
            "attachmentsByType": by_type.attachments.iter().map(|item| serde_json::json!({
                "name": item.name,
                "tokens": item.tokens,
            })).collect::<Vec<_>>(),
        },
        "apiUsage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cache_creation_input_tokens": usage.cache_creation_input_tokens,
            "cache_read_input_tokens": usage.cache_read_input_tokens,
        },
    })
}
