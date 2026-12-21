//! session-statusline 的 HTTP 端点：`POST /api/v2/session/{sessionID}/statusline`（v2-only）。
//!
//! 端点由 `session-statusline` 插件在自己的运行代次里注册，入参与响应取自 `core-openapi` 的
//! `session.statusline` 定义。本模块只做传输映射：query 的 `directory` 与 `workspace` 接受但
//! 不参与定位（会话 ID 已经唯一确定会话），请求体是客户端已知的简报字段，响应是状态栏命令
//! 的执行结果。
//!
//! 错误信封为：会话 ID 形状非法或请求体不合约 400，会话不存在 404。

use std::io;
use std::sync::Arc;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::SessionId;
use core_wire::requests::session::{SessionStatuslinePath, StatusLineRequest};
use core_wire::responses::session::StatusLineResponse;

use super::super::session_view::check_session_id;
use crate::codeagent::session_statusline::{SessionStatusline, StatuslineError};

/// 状态栏端点的路径；按契约只在 v2 提供。
const ROUTE: &str = "/api/v2/session/{sessionID}/statusline";

/// 把状态栏端点注册到当前运行代次的路由表上。
pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    statusline: Arc<SessionStatusline>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, ROUTE, {
        let statusline = Arc::clone(&statusline);
        move |Path(SessionStatuslinePath { session_id }): Path<SessionStatuslinePath>,
              Json(body): Json<StatusLineRequest>| {
            let statusline = Arc::clone(&statusline);
            async move { statusline_route(&statusline, session_id, body).await }
        }
    })?;
    Ok(())
}

async fn statusline_route(
    statusline: &SessionStatusline,
    session_id: String,
    body: StatusLineRequest,
) -> Result<Json<StatusLineResponse>, ApiError> {
    check_session_id(&session_id)?;
    let response = statusline
        .run(&SessionId::from(session_id), body)
        .await
        .map_err(statusline_error)?;
    Ok(Json(response))
}

/// 简报组装失败按语义映射状态码。
fn statusline_error(error: StatuslineError) -> ApiError {
    match error {
        StatuslineError::NotFound => ApiError::not_found("session.not_found", "Session not found"),
    }
}
