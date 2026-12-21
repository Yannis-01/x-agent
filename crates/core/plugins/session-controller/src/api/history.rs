//! `GET /api/v2/session/history`：项目级输入历史，对应 `session.history` 契约。
//!
//! query 与响应直接使用 `core-wire` 生成的 `SessionHistoryQuery` / `SessionHistoryResponse200`，
//! 字段名、`limit` 区间与错误码都按 `core-openapi` 的 `session.history` 契约来，本模块只做提取、
//! 校验和错误映射。历史条目本身由 [`PromptHistory`] 提供，插件在这里不持有业务状态。
//!
//! 契约里的 `sessionId` 只用于把当前会话的条目排到前面，`workspace` 不参与选取：历史按项目
//! 目录分区，跨会话共享，欢迎页（还没有会话）也要能检索。

use crate::prompt_history::{DEFAULT_LIMIT, HistoryEntry, MAX_LIMIT, PromptHistory};
use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Query};
use axum::{extract::Extension, http::StatusCode};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::session::SessionHistoryQuery;
use core_wire::responses::session::{SessionHistoryEntry, SessionHistoryResponse200};
use std::{io, sync::Arc};

/// `GET /api/v2/session/history` 的 HTTP 路径，对应 `session.history` 契约。
///
/// 契约只挂 v2（对内接口全量表里是 V2 数组），因此不注册 v1 路径。
pub const HISTORY_PATH: &str = "/api/v2/session/history";

/// 把输入历史端点注册到当前运行代次的 HTTP 路由上；代次退役时随之撤销。
pub fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    history: Arc<PromptHistory>,
) -> io::Result<()> {
    http.register(ctx, Method::GET, HISTORY_PATH, {
        let history = Arc::clone(&history);
        move |principal: Option<Extension<RequestPrincipal>>,
              Query(query): Query<SessionHistoryQuery>| {
            let history = Arc::clone(&history);
            // 只把「是否已经过宿主鉴别」传下去：历史按项目目录组织，不按调用者会话分区。
            async move { history_entries(history, principal.is_some(), query).await }
        }
    })?;
    Ok(())
}

/// 查询一个目录的输入历史。
///
/// 缺调用者身份直接 401；`directory` 是必填的项目过滤键，空白与 `limit` 越界按入参错误拒绝；
/// 存储读写失败映射为 500，且不回显本地路径或系统错误文本。
async fn history_entries(
    history: Arc<PromptHistory>,
    authenticated: bool,
    query: SessionHistoryQuery,
) -> Result<Json<SessionHistoryResponse200>, ApiError> {
    if !authenticated {
        return Err(unauthorized());
    }
    let directory = query.directory.trim();
    if directory.is_empty() {
        return Err(ApiError::validation_error(
            "session.invalid_request",
            "directory",
            "directory is required",
            &[],
        ));
    }
    let limit = match query.limit {
        None => DEFAULT_LIMIT,
        Some(limit) if (1..=MAX_LIMIT).contains(&limit) => limit,
        Some(_) => return Err(invalid_request("limit must be between 1 and 500")),
    };
    let entries = history
        .recent(directory, query.session_id.as_deref(), limit as usize)
        .await
        .map_err(|_| ApiError::internal("prompt history is unavailable"))?;
    Ok(Json(SessionHistoryResponse200 {
        entries: entries.into_iter().map(project).collect(),
    }))
}

/// 把落盘条目投影成契约里的条目；`sessionId` 与 `directory` 只参与服务端选取，不出现在响应里。
fn project(entry: HistoryEntry) -> SessionHistoryEntry {
    SessionHistoryEntry {
        display: entry.display,
        timestamp: entry.timestamp,
    }
}

fn invalid_request(message: &str) -> ApiError {
    ApiError::invalid_request("session.invalid_request", message)
}

/// 未经宿主鉴别的请求；错误码沿用 `session` 域的命名。
fn unauthorized() -> ApiError {
    // 401 允许 `Unauthorized` 分类，构造失败只可能来自契约表被改动。
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
    .expect("401 allows the unauthorized category")
    .with_error_code("session.unauthorized")
}
