//! `PATCH /api/v{1,2}/session/{session_id}`（`session.update`）：识别请求里的更新字段，分发给
//! 拥有该字段的领域服务，再把会话和各服务的实际结果组装成响应。
//!
//! 有写入路径的字段：
//! - `title`（rename）：经 `session-meta-title` 写成用户命名（`TitleSource::User`），沿用它的
//!   占位标题与门控规则，响应里的标题是写入后的实际显示值；
//! - `permission_mode`：经共享契约交给权限插件按会话切换，响应带上它返回的实际生效模式。
//!
//! 其余契约字段尚无写入路径，带这些字段的请求按无效请求拒绝，不返回未生效的成功响应。
//! 凭据校验由宿主统一完成，这里不判断调用者身份。
//!
//! 同时带 `permission_mode` 与 `title` 时，先确认两个服务都可用、再按权限模式 → 标题的顺序
//! 提交：权限字段失败时标题还没写，不会返回"请求失败但标题已生效"的响应。反向（标题已写、
//! 权限写入随后失败）仍可能留下已生效的标题，此时响应是错误，客户端按失败重试即可。

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::session::service::SessionMetaTitleService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session_meta::MetaError;
use context_management_contracts::session::session_meta_title::TitleSource;
use core_contracts::SessionId;
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::requests::session::SessionUpdateBody;
use permission_contracts::{
    SessionModeSwitch, SessionPermissionModeSwitchService, SwitchSessionPermissionMode,
};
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
    if request.tag.is_some()
        || request.metadata.is_some()
        || request.permission.is_some()
        || request.time.is_some()
    {
        return Err(invalid_request("session update field is not supported"));
    }
    let id = SessionId::from(session_id.to_owned());
    // 不存在的会话不能改名或切换权限模式。
    sessions.api.get_session(&id).await.map_err(session_error)?;
    // 两个有写入路径的字段都在写入前解析：服务缺席或取值非法直接失败，不留下半更新的响应。
    if request.title.is_some() {
        context
            .get::<SessionMetaTitleService>()
            .map_err(|_| ApiError::internal("title service is unavailable"))?;
    }
    if let Some(mode) = &request.permission_mode {
        permission_mode_text(mode)?;
        context
            .get::<SessionPermissionModeSwitchService>()
            .map_err(|_| ApiError::internal("permission service is unavailable"))?;
    }
    // 权限模式先提交：它失败时标题还没写。
    let mode = match request.permission_mode {
        Some(mode) => Some(switch_permission_mode(context, &id, &mode).await?),
        None => None,
    };
    if let Some(title) = request.title.as_deref() {
        rename_title(context, &id, title).await?;
    }
    // 写入之后重新读取会话：响应里的标题必须是写入后的实际显示值（占位标题按无操作处理）。
    let session = sessions.api.get_session(&id).await.map_err(session_error)?;
    let mut response = super::session::session_json(&session);
    if let Some(mode) = mode {
        response["permission_mode"] = serde_json::Value::String(mode);
    }
    Ok(response)
}

/// 经 `session-meta-title` 把标题写成用户命名。
///
/// 占位标题、空白标题沿用标题插件的规则（跳过落盘），此时显示标题保持不变——响应里的标题
/// 由调用方重新读取会话得到。
async fn rename_title(
    context: &cordis_plugin_sdk::Context,
    session_id: &SessionId,
    title: &str,
) -> Result<(), ApiError> {
    let service = context
        .get::<SessionMetaTitleService>()
        .map_err(|_| ApiError::internal("title service is unavailable"))?;
    let session_id = session_id.clone();
    let title = title.to_owned();
    service
        .call_async(move |service, _| async move {
            service
                .api
                .save_custom_title(&session_id, &title, TitleSource::User, None)
                .await
        })
        .await
        .map_err(|_| ApiError::internal("title service is unavailable"))?
        .map_err(title_error)
}

/// 标题写入失败：门控拒绝属于请求问题，其余按服务不可用处理。
fn title_error(error: MetaError) -> ApiError {
    match error {
        MetaError::Rejected { reason, .. } => invalid_request(&reason),
        MetaError::NotActive { .. } => invalid_request("session is not active"),
        _ => ApiError::internal("title was not applied"),
    }
}

/// 让权限插件切换这个会话的权限模式，返回它给出的实际生效模式。
///
/// 会话的权限模式只按 sessionId 记录，这里切换的就是工具执行读取的那条记录。
async fn switch_permission_mode(
    context: &cordis_plugin_sdk::Context,
    session_id: &SessionId,
    mode: &PermissionModeInput,
) -> Result<String, ApiError> {
    let mode = permission_mode_text(mode)?;
    let service = context
        .get::<SessionPermissionModeSwitchService>()
        .map_err(|_| ApiError::internal("permission service is unavailable"))?;
    let switch = SessionModeSwitch {
        session: session_id.to_string(),
        mode,
    };
    service
        .call_async(move |service, _| async move {
            service.switch_session_permission_mode(switch).await
        })
        .await
        .map_err(|_| ApiError::internal("permission service is unavailable"))?
        .map_err(|_| invalid_request("permission_mode was not applied"))
}

/// 权限模式的权威文本：无法识别的取值按无效请求拒绝。
fn permission_mode_text(mode: &PermissionModeInput) -> Result<String, ApiError> {
    serde_json::to_value(mode)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| invalid_request("permission_mode is not a known permission mode"))
}

fn invalid_request(message: &str) -> ApiError {
    super::session::invalid_request(message)
}

fn session_error(error: context_management_contracts::session::SessionError) -> ApiError {
    super::session::session_error(error)
}
