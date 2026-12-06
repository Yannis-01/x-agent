//! `PATCH /api/v{1,2}/session/{session_id}`（`session.update`）：识别请求里的更新字段，分发给
//! 拥有该字段的领域服务，再把会话和各服务的实际结果组装成响应。
//!
//! 目前只有权限模式有写入路径：交给权限插件按会话切换，响应带上它返回的实际生效模式。
//! 其余契约字段尚无写入路径，带这些字段的请求按无效请求拒绝，不返回未生效的成功响应。
//! 凭据校验由宿主统一完成，这里不判断调用者身份。

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use codeagent_plugin_permission::contracts::permission::{
    EvaluationScope, ManageSessionPermissionMode, ModeSelection,
};
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::requests::session::SessionUpdateBody;
use std::{io, sync::Arc};

/// 更新会话的 V1 与 V2 路径，处理相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 把更新会话的端点注册到当前运行代次的 HTTP 路由上，V1 与 V2 各注册一次。
///
/// `context` 用于在请求时解析权限服务：权限插件由宿主决定是否挂载。
pub fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    context: cordis_plugin_sdk::Context,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let item = format!("{prefix}/session/{{session_id}}");
        http.register(ctx, Method::PATCH, &item, {
            let sessions = Arc::clone(&sessions);
            let context = context.clone();
            move |Path(session_id): Path<String>, Json(body): Json<serde_json::Value>| {
                let sessions = Arc::clone(&sessions);
                let context = context.clone();
                async move {
                    update(&sessions, &context, &session_id, body)
                        .await
                        .map(Json)
                }
            }
        })?;
    }
    Ok(())
}

/// 更新会话。先确认会话存在，再按字段分发；响应以会话模块的会话为底，叠上各服务的实际结果。
async fn update(
    sessions: &SessionService,
    context: &cordis_plugin_sdk::Context,
    session_id: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, ApiError> {
    let request: SessionUpdateBody =
        serde_json::from_value(body).map_err(|_| invalid_request("invalid request body"))?;
    if request.title.is_some()
        || request.tag.is_some()
        || request.metadata.is_some()
        || request.permission.is_some()
        || request.time.is_some()
    {
        return Err(invalid_request("session update field is not supported"));
    }
    let id = SessionId::from(session_id.to_owned());
    // 不存在的会话不能切换权限模式。
    let session = sessions.api.get_session(&id).await.map_err(session_error)?;
    let mut response = super::session::session_json(&session);
    if let Some(mode) = request.permission_mode {
        let mode = switch_permission_mode(context, &id, &mode).await?;
        response["permission_mode"] = serde_json::Value::String(mode);
    }
    Ok(response)
}

/// 让权限插件切换这个会话的权限模式，返回它给出的实际生效模式。
///
/// 作用域与工具执行一致：对话运行时以自己的插件标识发起工具调用，这里沿用同一主体，
/// 切换的才是工具执行读取的那条权限记录。
async fn switch_permission_mode(
    context: &cordis_plugin_sdk::Context,
    session_id: &SessionId,
    mode: &PermissionModeInput,
) -> Result<String, ApiError> {
    let mode = serde_json::to_value(mode)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| invalid_request("permission_mode is not a known permission mode"))?;
    let service = context
        .get::<SessionPermissionModeService>()
        .map_err(|_| ApiError::internal("permission service is unavailable"))?;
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
        .map_err(|_| ApiError::internal("permission service is unavailable"))?
        .map_err(|_| invalid_request("permission_mode was not applied"))?;
    Ok(snapshot.binding.mode_id)
}

/// 工具执行时调用方使用的主体：对话运行时的插件标识。
fn tool_caller_subject() -> String {
    core_plugin_catalog::find("agent_runtime")
        .expect("agent_runtime is a built-in plugin")
        .plugin_id
        .to_owned()
}

fn invalid_request(message: &str) -> ApiError {
    super::session::invalid_request(message)
}

fn session_error(error: context_management_contracts::session::SessionError) -> ApiError {
    super::session::session_error(error)
}
