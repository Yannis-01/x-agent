//! `PATCH /api/v{1,2}/session/{sessionID}`（`session.update`）：识别请求里的更新字段，分发给
//! 拥有该字段的领域服务，再把会话和各服务的实际结果组装成响应。
//!
//! 有写入路径的字段：
//! - V2 专用的 `model` 单独提交，经模型选择服务设置或恢复默认模型；
//! - `metadata`：经 session-meta 把请求对象按顶层键 assign 进 `session:metadata` JSON 对象；
//! - `title`（rename）：经 `session-meta-title` 写成用户命名（`TitleSource::User`），沿用它的
//!   占位标题与门控规则，响应里的标题是写入后的实际显示值；
//! - `permission_mode`：经共享契约交给权限插件按会话切换，响应带上它返回的实际生效模式；
//! - `tag`：经 `session-meta-tag` 写入或移除（显式 `null` 表示移除），校验规则归该插件；
//! - `time.archived`：经 `session-archive` 归档（有值）或取消归档（`null` 或缺省）。
//!
//! `permission` 尚无写入路径，带该字段的请求按无效请求拒绝，不返回未生效的成功响应。
//! 宿主负责鉴权。持久切模还要求启动器或本机常驻客户端身份。
//!
//! 同时带多个字段时，先确认每个字段所属的服务都可用，再按权限模式 → 元数据 → 标题 → 标签 → 归档的
//! 顺序提交：排在前面的字段失败时后面的字段还没写。反向（后面的字段已写、更早的写入随后
//! 失败）不会发生，但前面已写的字段在后续失败时仍然生效，此时响应是错误，客户端按失败重试即可。

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use axum::Extension;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::SessionMetaTitleService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaTagService,
};
use context_management_contracts::session::session_archive::ArchiveError;
use context_management_contracts::session::session_meta::{
    MetaError, SESSION_METADATA_FIELD, SESSION_METADATA_PLUGIN, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_title::TitleSource;
use core_contracts::SessionId;
use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::requests::session::{SessionUpdateBody, SessionUpdatePath};
use model_selection_contracts::SessionUpdateV2;
use permission_contracts::{
    SessionModeSwitch, SessionPermissionModeSwitchService, SwitchSessionPermissionMode,
};
use std::{io, sync::Arc};

mod model;

/// 两个版本共用普通更新字段，只有 V2 接受持久切模。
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
        let item = format!("{prefix}/session/{{sessionID}}");
        http.register(ctx, Method::PATCH, &item, {
            let sessions = Arc::clone(&sessions);
            let context = context.clone();
            move |Path(SessionUpdatePath { session_id }): Path<SessionUpdatePath>,
                  principal: Option<Extension<RequestPrincipal>>,
                  native: Option<Extension<NativeResidentClient>>,
                  Json(body): Json<serde_json::Value>| {
                let sessions = Arc::clone(&sessions);
                let context = context.clone();
                async move {
                    if let Some(mode) = body
                        .get("permission_mode")
                        .and_then(serde_json::Value::as_str)
                        && context_management_contracts::parse_permission_mode(mode).is_none()
                    {
                        return Err(super::session::invalid_permission_mode());
                    }
                    let request = if prefix == "/api/v2" {
                        let model_only = body.as_object().is_some_and(|fields| fields.len() == 1);
                        let patch: SessionUpdateV2 = serde_json::from_value(body)
                            .map_err(|_| invalid_request("invalid request body"))?;
                        if let Some(model) = patch.model {
                            if !model_only {
                                return Err(invalid_request("model must be updated separately"));
                            }
                            return model::apply(
                                &sessions,
                                &context,
                                SessionId::from(session_id),
                                principal.map(|Extension(principal)| principal),
                                native.is_some(),
                                model,
                            )
                            .await
                            .map(Json);
                        }
                        patch.fields
                    } else {
                        serde_json::from_value(body)
                            .map_err(|_| invalid_request("invalid request body"))?
                    };
                    update(&sessions, &context, &session_id, request)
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
    request: SessionUpdateBody,
) -> Result<super::session::SessionProjection, ApiError> {
    if request.permission.is_some() {
        return Err(invalid_request("session update field is not supported"));
    }
    let id = SessionId::from(session_id.to_owned());
    // 不存在的会话不能改名、切换权限模式、改标签或归档。
    sessions.api.get_session(&id).await.map_err(session_error)?;
    // 有写入路径的字段都在写入前解析：服务缺席或取值非法直接失败，不留下半更新的响应。
    if request.title.is_some() {
        context
            .get::<SessionMetaTitleService>()
            .map_err(|_| ApiError::internal("title service is unavailable"))?;
    }
    if request.tag.is_some() {
        context
            .get::<SessionMetaTagService>()
            .map_err(|_| ApiError::internal("tag service is unavailable"))?;
    }
    if request.metadata.is_some() {
        context
            .get::<SessionMetaService>()
            .map_err(|_| ApiError::internal("metadata service is unavailable"))?;
    }
    // `time` 存在即经过归档通道：`archived` 有值是归档，为 `null` 或缺省是取消归档。
    let archived = request
        .time
        .as_ref()
        .is_some_and(|time| time.archived.is_some());
    if request.time.is_some() {
        context
            .get::<SessionArchiveService>()
            .map_err(|_| ApiError::internal("archive service is unavailable"))?;
    }
    if let Some(mode) = &request.permission_mode {
        permission_mode_text(mode)?;
        context
            .get::<SessionPermissionModeSwitchService>()
            .map_err(|_| ApiError::internal("permission service is unavailable"))?;
    }
    // 权限模式先提交：它失败时元数据与标题还没写。
    let mode = match request.permission_mode {
        Some(mode) => Some(switch_permission_mode(context, &id, &mode).await?),
        None => None,
    };
    if let Some(metadata) = request.metadata.as_ref() {
        assign_metadata(context, &id, metadata).await?;
    }
    if let Some(title) = request.title.as_deref() {
        rename_title(context, &id, title).await?;
    }
    // 字段存在才处理：字符串是写入，显式 `null` 是移除，未携带时不处理。
    if let Some(tag) = request.tag.as_ref() {
        set_tag(context, &id, tag.as_deref()).await?;
    }
    if request.time.is_some() {
        archive(context, &id, archived).await?;
    }
    // 写入之后重新读取会话：响应里的标题必须是写入后的实际显示值（占位标题按无操作处理）。
    let session = sessions.api.get_session(&id).await.map_err(session_error)?;
    let mut response = super::session::session_projection(session);
    // 服务返回实际生效的模式，可能是插件定义的扩展值。
    if let Some(mode) = mode {
        match serde_json::from_value(serde_json::json!(mode)) {
            Ok(known) => response.session.permission_mode = Some(known),
            Err(_) => response.custom_mode = Some(mode),
        }
    }
    Ok(response)
}

/// 把请求里的 metadata 顶层键 assign 进 `session:metadata` JSON 对象。
async fn assign_metadata(
    context: &cordis_plugin_sdk::Context,
    session_id: &SessionId,
    patch: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<(), ApiError> {
    let service = context
        .get::<SessionMetaService>()
        .map_err(|_| ApiError::internal("metadata service is unavailable"))?;
    let lookup = session_id.clone();
    let current = service
        .call_async(move |service, _| async move {
            service
                .api
                .get_session_meta(&lookup, SESSION_METADATA_PLUGIN, SESSION_METADATA_FIELD)
                .await
        })
        .await
        .map_err(|_| ApiError::internal("metadata service is unavailable"))?
        .map_err(|_| ApiError::internal("metadata could not be read"))?;
    let mut fields = match current {
        Some(serde_json::Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    for (key, value) in patch {
        fields.insert(key.clone(), value.clone());
    }
    let params = SetSessionMetaParams {
        session_id: session_id.clone(),
        plugin_name: SESSION_METADATA_PLUGIN.to_owned(),
        name: SESSION_METADATA_FIELD.to_owned(),
        value: serde_json::Value::Object(fields),
        operation_id: None,
        expected_revision: None,
        expected_metadata_projection_revision: None,
    };
    service
        .call_async(
            move |service, _| async move { service.api.set_session_meta_detached(params).await },
        )
        .await
        .map_err(|_| ApiError::internal("metadata service is unavailable"))?
        .map_err(metadata_error)?;
    Ok(())
}

/// metadata 写入失败：门控拒绝与会话未激活属于请求问题，其余按写入失败处理。
fn metadata_error(error: MetaError) -> ApiError {
    match error {
        MetaError::Rejected { reason, .. } => invalid_request(&reason),
        MetaError::NotActive { .. } => invalid_request("session is not active"),
        _ => ApiError::internal("metadata was not applied"),
    }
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

/// 经 `session-meta-tag` 写入或移除标签；`None` 表示移除。
async fn set_tag(
    context: &cordis_plugin_sdk::Context,
    session_id: &SessionId,
    tag: Option<&str>,
) -> Result<(), ApiError> {
    let service = context
        .get::<SessionMetaTagService>()
        .map_err(|_| ApiError::internal("tag service is unavailable"))?;
    let session_id = session_id.clone();
    let tag = tag.map(str::to_owned);
    service
        .call_async(move |service, _| async move {
            service.api.set_tag(&session_id, tag.as_deref()).await
        })
        .await
        .map_err(|_| ApiError::internal("tag service is unavailable"))?
        .map_err(tag_error)
}

/// 标签写入失败：校验未通过与会话未激活属于请求问题，其余按写入失败处理。
fn tag_error(error: MetaError) -> ApiError {
    match error {
        MetaError::Rejected { reason, .. } => invalid_request(&reason),
        MetaError::NotActive { .. } => invalid_request("session is not active"),
        _ => ApiError::internal("tag was not applied"),
    }
}

/// 让 `session-archive` 归档或取消归档这个会话。
async fn archive(
    context: &cordis_plugin_sdk::Context,
    session_id: &SessionId,
    archived: bool,
) -> Result<(), ApiError> {
    let service = context
        .get::<SessionArchiveService>()
        .map_err(|_| ApiError::internal("archive service is unavailable"))?;
    service
        .call_async(move |service, _| async move {
            service.api.archive_session(session_id, archived).await
        })
        .await
        .map_err(|_| ApiError::internal("archive service is unavailable"))?
        .map_err(archive_error)
}

/// 归档失败：ID 形状非法与会话不存在是请求问题，其余按归档失败处理。
fn archive_error(error: ArchiveError) -> ApiError {
    match error {
        ArchiveError::InvalidSessionId => invalid_request("invalid session id"),
        ArchiveError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        ArchiveError::Persistence(_) => ApiError::internal("archive was not applied"),
    }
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
        .ok_or_else(super::session::invalid_permission_mode)
}

fn invalid_request(message: &str) -> ApiError {
    super::session::invalid_request(message)
}

fn session_error(error: context_management_contracts::session::SessionError) -> ApiError {
    super::session::session_error(error)
}
