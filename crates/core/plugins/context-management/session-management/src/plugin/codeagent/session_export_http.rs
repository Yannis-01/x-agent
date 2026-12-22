//! session-export 的 HTTP 端点：`POST /api/v2/session/{sessionID}/export`（v2-only）。
//!
//! 端点由 `session-export` 插件在自己的运行代次里注册，导出能力来自
//! `codeagent::session_export`；本模块只做传输映射：query 的 `directory` 兼作输出目录，`workspace`
//! 限定会话所属工作区，body 的 `filename` 是可选的导出文件名，是否追加子代理转录由环境变量
//! `CODEAGENT3_EXPORT_SUBAGENTS` 决定。响应按 `session.export` 契约投影为 `ExportResponse`。
//!
//! TODO(session-export): HTTP 层目前拿不到请求断开信号，导出过程中无法按客户端断开取消；
//! `agent_plugin_http` 提供取消令牌提取器后把它接到 `SessionExport::export` 的 `cancel` 参数。

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Path, Query};
use axum::http::StatusCode;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{SessionId, WorkspaceId};
use core_wire::requests::session::{SessionExportBody, SessionExportPath, SessionExportQuery};
use core_wire::responses::session::SessionExportResponse200;
use serde_json::Value;

use super::super::session_view::check_session_id;
use crate::codeagent::session_export::{
    ExportError, ExportRequest, ExportRevision, SessionExport, subagents_enabled,
};

/// 导出端点的路径；按设计只在 v2 提供。
const ROUTE: &str = "/api/v2/session/{sessionID}/export";

/// 把导出端点注册到当前运行代次的 HTTP 路由上。
pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    export: Arc<SessionExport>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, ROUTE, {
        let export = Arc::clone(&export);
        move |Path(SessionExportPath { session_id }): Path<SessionExportPath>,
              Query(query): Query<SessionExportQuery>,
              Json(body): Json<SessionExportBody>| {
            let export = Arc::clone(&export);
            async move { export_session(export, session_id, query, body).await }
        }
    })?;
    Ok(())
}

async fn export_session(
    export: Arc<SessionExport>,
    session_id: String,
    query: SessionExportQuery,
    body: SessionExportBody,
) -> Result<Json<Value>, ApiError> {
    check_session_id(&session_id)?;
    let receipt = export
        .export(
            ExportRequest {
                session_id: SessionId::from(session_id),
                // 外部端点默认导出最新已提交版本。
                revision: ExportRevision::Latest,
                directory: query.directory.map(PathBuf::from),
                workspace_id: query.workspace.map(WorkspaceId::from),
                filename: body.filename,
                include_subagents: subagents_enabled(),
            },
            None,
        )
        .await
        .map_err(export_error)?;
    let response = SessionExportResponse200 {
        file_path: receipt.file_path.to_string_lossy().into_owned(),
        filename: receipt.filename,
        message_count: receipt.message_count as f64,
        byte_size: receipt.byte_size as f64,
    };
    let value = serde_json::to_value(&response)
        .map_err(|_| ApiError::internal("session export response is not serializable"))?;
    Ok(Json(value))
}

/// 导出错误按语义映射状态码：入参非法 400，会话不存在或无消息 404，导出文件已存在 409，
/// 其余 500。错误正文不含输出文件的绝对路径。
fn export_error(error: ExportError) -> ApiError {
    match error {
        ExportError::InvalidInput(detail) => {
            ApiError::invalid_request("session.invalid_request", detail)
        }
        ExportError::NotFound => ApiError::not_found(
            "session.export.not_found",
            "Session not found or has no messages",
        ),
        ExportError::FileAlreadyExists(_) => ApiError::new(
            StatusCode::CONFLICT,
            ApiErrorCode::FileWriteFailed,
            "export file already exists",
        )
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .with_error_code("session.export.file_write_failed"),
        other => ApiError::internal(other.to_string()),
    }
}
