//! `PATCH /api/v{1,2}/session/{session_id}`：识别请求里的更新字段，分发给拥有该字段的领域服务，
//! 再把会话和各服务的实际结果组装成响应。
//!
//! 目前只有权限模式有写入路径：交给权限插件按会话切换，响应带上它返回的实际生效模式。
//! 其余契约字段尚无写入路径，带这些字段的请求按无效请求拒绝，不返回未生效的成功响应。

use super::{
    ApiResult, Generation, MAX_PROMPT_BYTES, error_response, problem, read_json,
    runtime_unavailable, unauthenticated, valid_session_id,
};
use axum::{
    Json,
    extract::{Extension, Path},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use codeagent_plugin_permission::contracts::permission::{
    EvaluationScope, ManageSessionPermissionMode, ModeSelection,
};
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{SessionError, SessionResponse};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::requests::session::SessionUpdateBody;
use core_wire::responses::session::Session;
use std::sync::Arc;

/// `session_update` 的 HTTP 边界：只做提取，字段分发与响应组装交给 [`update`]。
///
/// `generation` 是注册路由时绑定的本次代次依赖；代次已退役时由调用方传入 `None`。
pub async fn session_update(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    Path(session_id): Path<String>,
    body: axum::body::Body,
) -> Response {
    // 调用者身份只由宿主在凭据检查通过后写入；没有身份说明请求未经宿主鉴别。
    if principal.is_none() {
        return error_response(Box::new(unauthenticated()));
    }
    let Some(generation) = generation else {
        return error_response(Box::new(runtime_unavailable()));
    };
    match update(&generation, &session_id, body).await {
        Ok(session) => (StatusCode::OK, Json(session)).into_response(),
        Err(error) => error_response(error),
    }
}

async fn update(
    generation: &Generation,
    session_id: &str,
    body: axum::body::Body,
) -> ApiResult<Session> {
    if !valid_session_id(session_id) {
        return Err(Box::new(problem("validation", "invalid session id", false)));
    }
    let request: SessionUpdateBody = read_json(body, MAX_PROMPT_BYTES).await?;
    if request.title.is_some()
        || request.tag.is_some()
        || request.metadata.is_some()
        || request.permission.is_some()
        || request.time.is_some()
    {
        return Err(Box::new(problem(
            "validation",
            "session update field is not supported",
            false,
        )));
    }
    let id = SessionId::from(session_id.to_owned());
    // 先确认会话存在：不存在的会话不能切换权限模式。
    let session = generation.session(&id).await?;
    let permission_mode = match request.permission_mode {
        Some(mode) => Some(generation.switch_permission_mode(&id, &mode).await?),
        None => None,
    };
    Ok(assemble(&session, permission_mode))
}

impl Generation {
    /// 读取会话模块里的会话；会话不存在按 `not_found` 返回。
    async fn session(&self, session_id: &SessionId) -> ApiResult<SessionResponse> {
        let service = self
            .context
            .get::<SessionService>()
            .map_err(|_| service_unavailable("session"))?;
        service
            .call_async(|service, _| {
                let session_id = session_id.clone();
                async move { service.api.get_session(&session_id).await }
            })
            .await
            .map_err(|_| service_unavailable("session"))?
            .map_err(|error| match error {
                SessionError::NotFound => {
                    Box::new(problem("not_found", "session not found", false))
                }
                SessionError::InvalidInput(_) => {
                    Box::new(problem("validation", "invalid session id", false))
                }
                _ => Box::new(problem("internal", "session could not be read", false)),
            })
    }

    /// 让权限插件切换这个会话的权限模式，返回它给出的实际生效模式。
    ///
    /// 作用域与工具执行一致：对话运行时以自己的插件标识发起工具调用，这里沿用同一主体，
    /// 切换的才是工具执行读取的那条权限记录。
    async fn switch_permission_mode(
        &self,
        session_id: &SessionId,
        mode: &PermissionModeInput,
    ) -> ApiResult<String> {
        let mode = serde_json::to_value(mode)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or_else(|| Box::new(problem("validation", "invalid permission mode", false)))?;
        let service = self
            .context
            .get::<SessionPermissionModeService>()
            .map_err(|_| service_unavailable("permission"))?;
        let scope = EvaluationScope {
            subject: tool_caller_subject(),
            workspace: None,
            session: session_id.to_string(),
        };
        let snapshot = service
            .call_async(move |service, _| {
                let command = ModeSelection::new(scope, mode);
                async move { service.set_session_permission_mode(command).await }
            })
            .await
            .map_err(|_| service_unavailable("permission"))?
            .map_err(|_| {
                Box::new(problem(
                    "validation",
                    "permission mode was not applied",
                    false,
                ))
            })?;
        Ok(snapshot.binding.mode_id)
    }
}

/// 工具执行时调用方使用的主体：对话运行时的插件标识。
fn tool_caller_subject() -> String {
    core_plugin_catalog::find("agent_runtime")
        .expect("agent_runtime is a built-in plugin")
        .plugin_id
        .to_owned()
}

fn service_unavailable(service: &str) -> Box<core_wire::ErrorResponse> {
    Box::new(problem(
        "unavailable",
        &format!("{service} service is unavailable"),
        false,
    ))
}

/// 按会话接口的响应定义组装：会话本身的字段来自会话模块，权限模式取权限插件的实际结果。
/// 会话模块没有的信息留空；结果不符合响应定义属于编程错误。
fn assemble(session: &SessionResponse, permission_mode: Option<String>) -> Session {
    let info = &session.info;
    let mut value = serde_json::json!({
        "id": info.id.to_string(),
        "slug": "",
        "projectID": info.project_id,
        "directory": info.directory,
        "title": session.title.clone().unwrap_or_default(),
        "version": info.version.clone().unwrap_or_default(),
        "time": { "created": info.time.created.unwrap_or(0) },
    });
    if let Some(parent) = &info.parent_id {
        value["parentID"] = serde_json::Value::String(parent.to_string());
    }
    if !session.metadata.is_empty() {
        value["metadata"] = serde_json::json!(session.metadata);
    }
    if let Some(mode) = permission_mode {
        value["permission_mode"] = serde_json::Value::String(mode);
    }
    serde_json::from_value(value).unwrap_or_else(|error| {
        panic!("the assembled session must fit the session response definition: {error}")
    })
}
