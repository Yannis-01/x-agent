//! 会话的创建端点，按对外 API 设计实现。
//!
//! 会话本身由会话插件提供（`SessionService`），这里只负责接口。创建请求里的参数（例如
//! `title`）属于接口层的约定：会话插件不解释它们，只把它们原样放进 `session/created` 事件，
//! 由订阅方（例如 session-meta）取用。会话的其余端点留在会话插件里。
//!
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Query, StatusCode};
use axum::Extension;
use context_management_contracts::session::service::{SessionInfoGetEvent, SessionService};
use context_management_contracts::session::session_meta::SESSION_METADATA_FIELD;
use context_management_contracts::session::{
    CreateSessionParams, ParentType, SessionError, SessionResponse,
};
use context_management_contracts::transcript::TranscriptError;
use context_management_contracts::{parse_permission_mode, session_slug};
use cordis_plugin_sdk::Context;
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::requests::session::{
    SessionCreateQuery, SessionCreateRequest, SessionCreateRequestModel,
};
use core_wire::responses::session::{
    Session, SessionModel, SessionParentType as WireSessionParentType, SessionTime,
};
use model_access_contracts::ModelSelectionError;
use model_selection_contracts::TranscriptModelWriter;
use serde::Deserialize;
use std::{collections::BTreeMap, io, sync::Arc};

/// 创建会话的 V1 与 V2 路径，处理相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 创建参数与旧客户端的兼容解码。标准请求由 SessionCreateRequest 解析。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default, rename = "parentID", alias = "parentId")]
    parent_id: Option<String>,
    agent: Option<String>,
    #[serde(default)]
    metadata: Option<BTreeMap<String, serde_json::Value>>,
    model: Option<CreateModel>,
    #[serde(default)]
    permission: Option<serde_json::Value>,
    // 契约里这个字段是 `permission_mode`，不随结构体其余字段转成小驼峰。`permissionMode` 是早期
    // 接口唯一接受的写法，继续兼容；两种写法都不能静默丢弃，否则会话会以默认模式登记。
    #[serde(default, rename = "permission_mode", alias = "permissionMode")]
    permission_mode: Option<String>,
    #[serde(default, rename = "workspaceID", alias = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(default)]
    set_current_as_parent: bool,
    dispose_session_id: Option<String>,
    // `disablePersistence`（结构体统一走小驼峰）为真时新会话只存在于进程内存：不写转录、不可恢复、
    // 不出现在会话列表里；缺省为假，保持既有落盘行为。
    #[serde(default)]
    disable_persistence: bool,
}

impl CreateBody {
    fn decode(value: serde_json::Value) -> Result<Self, serde_json::Error> {
        // 仅对象走 SDK 契约。旧别名、字符串模型及 disablePersistence 等扩展沿用原解析。
        // 枚举也能反序列化对象形式，但原接口只允许字符串模式。
        if value.is_object()
            && value
                .get("permission_mode")
                .is_none_or(serde_json::Value::is_string)
            && let Ok(request) = SessionCreateRequest::deserialize(&value)
        {
            return Ok(Self {
                session_id: request.session_id,
                parent_id: request.parent_id,
                agent: request.agent,
                metadata: request.metadata,
                model: request.model.map(CreateModel::Selection),
                permission: value.get("permission").cloned(),
                permission_mode: value
                    .get("permission_mode")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                workspace_id: request.workspace_id,
                set_current_as_parent: request.set_current_as_parent.unwrap_or_default(),
                dispose_session_id: request.dispose_session_id,
                disable_persistence: false,
            });
        }
        serde_json::from_value(value)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/api/session/tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(untagged)]
enum CreateModel {
    Selection(SessionCreateRequestModel),
    Legacy(String),
}

/// 把创建会话的端点注册到当前运行代次的 HTTP 路由上，V1 与 V2 各注册一次。
pub fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    context: Context,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let collection = format!("{prefix}/session");
        // 请求体先按原始 JSON 接收：其中的参数要原样转交给 `session/created` 的订阅方，然后再
        // 按接口约定解析。
        http.register(ctx, Method::POST, &collection, {
            let sessions = Arc::clone(&sessions);
            let context = context.clone();
            move |principal: Option<Extension<RequestPrincipal>>,
                  Query(query): Query<SessionCreateQuery>,
                  Json(body): Json<serde_json::Value>| {
                let sessions = Arc::clone(&sessions);
                let context = context.clone();
                async move {
                    create(
                        &sessions,
                        &context,
                        principal.map(|Extension(principal)| principal),
                        query,
                        body,
                    )
                    .await
                }
            }
        })?;
    }
    Ok(())
}

/// 创建会话。请求体里的全部参数原样转交给 `session/created` 的订阅方（键是请求里的字段
/// 名），例如 `title`。标题由订阅方异步写入，响应里直接给出请求中的 `title`。
async fn create(
    sessions: &SessionService,
    context: &Context,
    principal: Option<RequestPrincipal>,
    query: SessionCreateQuery,
    body: serde_json::Value,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut params: BTreeMap<String, serde_json::Value> = body
        .as_object()
        .map(|fields| {
            fields
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    // 契约的 metadata 是对象；保留原始字段名转交给订阅方的同时校验形状，非法类型按请求体错误拒绝。
    if params
        .get("metadata")
        .is_some_and(|value| !value.is_object())
    {
        return Err(invalid_request("metadata must be an object"));
    }
    let body = CreateBody::decode(body).map_err(|_| invalid_request("invalid request body"))?;
    if let Some(metadata) = body.metadata {
        params.insert(
            "metadata".to_owned(),
            serde_json::Value::Object(metadata.into_iter().collect()),
        );
    }
    let id = |value: Option<String>| value.map(SessionId::from);
    let permission_mode = match body.permission_mode.as_deref() {
        None | Some("") => None,
        Some(name) => Some(parse_permission_mode(name).ok_or_else(invalid_permission_mode)?),
    };
    let session_id = body.session_id.map(SessionId::from);
    let workspace = query.workspace.or(body.workspace_id);
    let routes = principal.map(|principal| match principal {
        RequestPrincipal::Launcher => None,
        RequestPrincipal::Device { owner_id } => {
            Some(ModelRouteScope::new(owner_id, workspace.clone()))
        }
    });
    let (selection, legacy_model) = match body.model {
        Some(CreateModel::Selection(model)) => {
            let routes = routes.ok_or_else(|| {
                ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    ApiErrorCode::Unauthorized,
                    "session creation requires authentication",
                )
                .expect("unauthorized error supports HTTP 401")
            })?;
            let model = ModelRef {
                provider_id: Some(model.provider_id),
                model_id: model.id,
            };
            let writer = context
                .get::<TranscriptModelWriter>()
                .map_err(|_| model_selection_unavailable())?;
            writer
                .call(|service, _| service.0.validate(routes.as_ref(), &model))
                .map_err(|_| model_selection_unavailable())?
                .map_err(|error| match error {
                    ModelSelectionError::ModelUnavailable => {
                        invalid_request("model is not available")
                    }
                    _ => model_selection_unavailable(),
                })?;
            (Some((writer, model)), None)
        }
        Some(CreateModel::Legacy(model)) => (None, Some(model)),
        None => {
            // 创建事件没有调用方身份。在这里按当前用户和工作区解析默认值，
            // 避免设备会话误用 Launcher 的个人默认；目录尚未就绪时仍允许创建空会话。
            let selection = match (routes, context.get::<TranscriptModelWriter>()) {
                (Some(routes), Ok(writer)) => writer
                    .call_async(
                        move |service, _| async move { service.0.initial_model(routes).await },
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|model| (writer, model)),
                _ => None,
            };
            (selection, None)
        }
    };
    let title = params.get("title").cloned();
    let created = sessions
        .api
        .create_session(CreateSessionParams {
            session_id,
            cwd: query.directory.map(Into::into),
            workspace_id: workspace.map(Into::into),
            parent_session_id: id(body.parent_id),
            agent: body.agent,
            model: legacy_model,
            permission: body.permission,
            permission_mode,
            set_current_as_parent: body.set_current_as_parent,
            dispose_session_id: id(body.dispose_session_id),
            disable_persistence: body.disable_persistence,
            params,
        })
        .await
        .map_err(session_error)?;
    let selected_model = if let Some((writer, model)) = selection {
        let session_id = created.context.session_id.clone();
        let selected = model.clone();
        let result = writer
            .call_async(move |service, _| async move {
                service.0.initialize(&session_id, &selected).await
            })
            .await;
        if !matches!(result, Ok(Ok(()))) {
            if sessions
                .api
                .delete_session(&created.context.session_id)
                .await
                .is_err()
            {
                agent_telemetry::event!(Warn, "session_creation_cleanup_failed");
                tracing::warn!("session_creation_cleanup_failed");
            }
            return Err(model_selection_unavailable());
        }
        Some(model)
    } else {
        None
    };
    let response = sessions
        .api
        .get_session(&created.context.session_id)
        .await
        .map_err(session_error)?;
    let mut response = session_projection(response);
    if let Some(workspace_id) = sessions
        .api
        .get_workspace_id(&created.context.session_id)
        .ok()
        .flatten()
    {
        response.session.workspace_id = Some(workspace_id.as_str().to_owned());
    }
    if let Some(model) = selected_model
        && let Some(provider_id) = model.provider_id
    {
        response.session.model = Some(SessionModel {
            provider_id,
            id: model.model_id,
            variant: None,
        });
    }
    if let Some(serde_json::Value::String(title)) = title
        && !title.trim().is_empty()
    {
        response.session.title = title;
    }
    response.session.permission_mode =
        effective_permission_mode(context, &created.context.session_id).await;
    let response = dispatch_info_get_waterfall(&context.root(), serde_json::json!(response)).await;
    Ok(Json(response))
}

/// 派发 `post/session/get` waterfall：补齐 `gitBranch` 等会话对象上的领域字段。
///
/// 与 GET 会话端点一致，没有订阅方时原样返回；分发失败只记日志，不改变会话创建结果。
pub(super) async fn dispatch_info_get_waterfall(
    root: &Context,
    body: serde_json::Value,
) -> serde_json::Value {
    let terminal_body = body.clone();
    match root
        .waterfall::<SessionInfoGetEvent, _, _>(body, move |body| async move { Ok(body) })
        .await
    {
        Ok(body) => body,
        Err(error) => {
            agent_telemetry::event!(Warn, "session_create_info_get_waterfall_failed");
            tracing::warn!(
                target: "codeagent_session_controller",
                { "error.type" = match error {
                    cordis_plugin_sdk::DispatchError::Callbacks(_) => "listener_failed",
                    cordis_plugin_sdk::DispatchError::Terminal(_) => "terminal_failed",
                    _ => "dispatch_failed",
                } },
                "session_create_info_get_waterfall_failed"
            );
            terminal_body
        }
    }
}

/// 会话当前生效的权限模式，由权限插件提供；只保留契约里已知的模式。
async fn effective_permission_mode(
    context: &Context,
    session_id: &SessionId,
) -> Option<PermissionModeInput> {
    let mode = permission_contracts::query_session_permission_mode(context, session_id.to_string())
        .await?;
    serde_json::from_value::<PermissionModeInput>(serde_json::json!(mode)).ok()
}

pub(super) fn model_selection_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        "session model selection is unavailable",
    )
    .expect("service unavailable error supports HTTP 503")
}

pub(super) fn invalid_permission_mode() -> ApiError {
    ApiError::validation_error(
        "session.invalid_request",
        "permission_mode",
        "Invalid option",
        &[
            "default",
            "acceptEdits",
            "bypassPermissions",
            "dontAsk",
            "plan",
            "auto",
        ],
    )
}

pub(super) fn invalid_request(message: &str) -> ApiError {
    ApiError::invalid_request("session.invalid_request", message)
}

pub(super) fn session_error(error: SessionError) -> ApiError {
    match error {
        SessionError::InvalidInput(detail) => {
            ApiError::invalid_request("session.invalid_request", detail)
        }
        SessionError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        SessionError::Transcript(TranscriptError::BackendUnavailable { session_id }) => {
            // 存储层用 `BackendUnavailable` 同时表示“ID 非法”和“后端未注册”；ID 非法属于入参问题。
            if session_id.is_empty()
                || context_management_contracts::validate_session_id(&SessionId::from(
                    session_id.clone(),
                ))
                .is_err()
            {
                ApiError::invalid_request("session.invalid_request", "invalid session id")
            } else {
                ApiError::internal("transcript backend unavailable")
            }
        }
        SessionError::Transcript(error) => ApiError::internal(format!("{error:?}")),
        SessionError::PersistenceDisabled => {
            ApiError::invalid_request("session.invalid_request", "session persistence is disabled")
        }
        other => ApiError::internal(format!("{other:?}")),
    }
}

/// SDK 计数使用 f64，这三个端点保留历史整数格式及 u64 精度。
#[derive(serde::Serialize)]
pub(super) struct SessionProjection {
    #[serde(flatten)]
    pub session: Session,
    #[serde(rename = "fileSize", skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    #[serde(rename = "messageCount", skip_serializing_if = "Option::is_none")]
    pub message_count: Option<u64>,
    // PATCH 返回权限插件实际应用的模式，允许契约枚举之外的自定义名称。
    #[serde(rename = "permission_mode", skip_serializing_if = "Option::is_none")]
    pub custom_mode: Option<String>,
}

pub(super) fn session_projection(detail: SessionResponse) -> SessionProjection {
    let metadata = Some(response_metadata(&detail));
    let time = detail.info.time;
    let file_size = detail.file_size;
    let message_count = detail.message_count;
    let session = Session {
        id: detail.info.id.to_string(),
        // `slug` 在契约里是必填字符串；用会话 ID 派生的短标识填充。
        slug: session_slug(detail.info.id.as_str()),
        project_id: detail.info.project_id,
        workspace_id: None,
        directory: detail.info.directory.to_string_lossy().into_owned(),
        path: None,
        parent_id: detail.info.parent_id.map(|id| id.to_string()),
        parent_type: detail.info.parent_type.map(wire_parent_type),
        summary: None,
        cost: None,
        tokens: None,
        share: None,
        // 契约的 title 是必填字符串。
        title: detail.title.unwrap_or_default(),
        agent: None,
        model: None,
        version: detail.info.version.unwrap_or_default(),
        metadata,
        time: SessionTime {
            created: time
                .created
                .map(|created| created as f64)
                .unwrap_or_default(),
            // 会话契约只有 `time.updated`，没有单独的 `modified`。
            updated: time.updated.map(|modified| modified as f64),
            compacting: None,
            archived: time
                .archived
                .as_deref()
                .and_then(|archived| archived.parse::<f64>().ok()),
        },
        permission: None,
        permission_mode: None,
        revert: None,
        first_prompt: None,
        custom_title: None,
        git_branch: None,
        // `tag` 在契约里是可空值：有标签时 `Some(Some(_))`，没有标签时省略整个键。
        tag: detail.tag.map(Some),
        status: None,
        active_prompt_id: None,
        active_message_id: None,
        file_size: None,
        message_count: None,
    };
    SessionProjection {
        session,
        file_size,
        message_count,
        custom_mode: None,
    }
}

/// HTTP Session 对象的 `metadata`：只输出用户 metadata 的 JSON 对象，内部插件字段不从这里输出。
pub(super) fn response_metadata(
    item: &SessionResponse,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    match item.metadata.get(SESSION_METADATA_FIELD) {
        Some(serde_json::Value::Object(fields)) => fields
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => Default::default(),
    }
}

/// 把契约的父子关系形态投影成 wire 类型。
fn wire_parent_type(parent_type: ParentType) -> WireSessionParentType {
    match parent_type {
        ParentType::Root => WireSessionParentType::Root,
        ParentType::ForkRoot => WireSessionParentType::ForkRoot,
        ParentType::Parent => WireSessionParentType::Parent,
    }
}
