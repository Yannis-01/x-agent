//! `GET /api/v1|v2/session/{session_id}/children`：列出会话下、有子代理元数据的下级会话。
//!
//! 响应是契约里的 `SessionArray`（`core-wire` 的 `Session` 数组），只填 `Session` 已经声明的
//! 字段，不附加契约之外的顶层属性。数据来源分三层：
//!
//! 1. **子代理元数据**（`SubagentMetadataStore::read_metadata`）：判断这个下级会话是不是子代理，
//!    并提供 `parentID`；没有元数据、元数据损坏或 `parentID` 不一致的会话直接跳过。
//! 2. **会话详情**（`SessionApi::get_session`）：`messageCount`、`time.created`/`time.updated`
//!    以及 `title`/`tag`/`fileSize` 等 `Session` 已有字段。
//! 3. **会话元数据快照**（`SessionMetaApi::get_session_metas`）：首个用户提示 `firstPrompt`。
//!
//! 子代理元数据服务缺席时整条端点按 `unavailable` 拒绝：没有它就无法判断哪些下级会话是子代理，
//! 返回空数组会把"能力缺席"伪装成"没有子代理"。
//!
//! 错误统一使用 `ApiError` 信封：参数非法 400、未鉴别 401、会话不存在 404、能力缺席 503、其余 500。

use super::session::wire_parent_type;
use super::{Generation, valid_session_id};
use agent_plugin_http::{ApiError, ApiErrorCode, StatusCode};
use axum::{Json, extract::Extension};
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta_title::{FIRST_PROMPT, TITLE_PLUGIN_NAME};
use context_management_contracts::session::{ForkError, SessionError, SessionResponse};
use context_management_contracts::session_slug;
use core_contracts::{AgentId, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::session::{Session, SessionArray, SessionTime};
use std::sync::Arc;
use subagent_contracts::SubagentMetadataService;
use subagent_contracts::subagent::{
    SubagentMetadata, SubagentMetadataLocation, SubagentMetadataStore,
};

/// `GET /api/{version}/session/{session_id}/children` 的路径后缀。
pub const SESSION_CHILDREN_SUFFIX: &str = "/session/{session_id}/children";

/// `session.children` 的 HTTP 边界：只做鉴权与代次检查，组合逻辑交给 [`children`]。
pub async fn session_children(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    session_id: String,
) -> Result<Json<SessionArray>, ApiError> {
    // 调用者身份只由宿主在凭据检查通过后写入；没有身份说明请求未经宿主鉴别。
    if principal.is_none() {
        return Err(unauthorized());
    }
    let Some(generation) = generation else {
        return Err(unavailable(
            "the session controller generation has been retired",
        ));
    };
    children(&generation, &session_id).await.map(Json)
}

/// 列出会话下的子代理会话，按创建时间升序（同一毫秒按标识定序）。
async fn children(generation: &Generation, session_id: &str) -> Result<SessionArray, ApiError> {
    if !valid_session_id(session_id) {
        return Err(invalid_request("invalid session id"));
    }
    // 元数据服务晚于本插件挂载：每次请求从根上下文解析，拿到的是当下存活的那一份。
    let Some(metadata_store) = subagent_metadata_store(generation) else {
        return Err(unavailable("the subagent metadata service is unavailable"));
    };
    let parent_session_id = SessionId::from(session_id.to_owned());
    let listed = generation
        .sessions
        .api
        .list_children(&parent_session_id)
        .await
        .map_err(fork_error)?;
    let mut children = Vec::with_capacity(listed.len());
    for child in listed {
        if let Some(view) = child_view(
            generation,
            metadata_store.as_ref(),
            &parent_session_id,
            &child,
        )
        .await?
        {
            children.push(view);
        }
    }
    children.sort_by(|left, right| {
        left.time
            .created
            .total_cmp(&right.time.created)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(children)
}

/// 从根上下文取出子代理元数据存储；服务缺席或已随代次退役时返回 `None`。
fn subagent_metadata_store(generation: &Generation) -> Option<Arc<dyn SubagentMetadataStore>> {
    generation
        .root
        .get::<SubagentMetadataService>()
        .ok()
        .and_then(|service| {
            service
                .call(|service, _| Arc::clone(&service.metadata_store))
                .ok()
        })
}

/// 把一个下级会话投影成契约里的 `Session`；没有可用元数据时返回 `None`（该会话被跳过）。
async fn child_view(
    generation: &Generation,
    metadata_store: &dyn SubagentMetadataStore,
    parent_session_id: &SessionId,
    listed: &SessionResponse,
) -> Result<Option<Session>, ApiError> {
    let child_session_id = listed.info.id.clone();
    let location = SubagentMetadataLocation {
        parent_session_id: parent_session_id.clone(),
        agent_id: AgentId::from(child_session_id.as_str()),
    };
    let Some(metadata) = read_metadata(metadata_store, &location).await else {
        return Ok(None);
    };
    let Some(parent_id) = resolve_parent_id(&metadata, listed, parent_session_id) else {
        return Ok(None);
    };
    let detail = match generation.sessions.api.get_session(&child_session_id).await {
        Ok(detail) => detail,
        // 列目录与读详情之间被删除：不算下级，不报错。
        Err(SessionError::NotFound) => return Ok(None),
        Err(error) => return Err(session_error(error)),
    };
    let first_prompt = first_prompt(generation, &child_session_id).await;
    Ok(Some(session_projection(
        child_session_id.as_str(),
        parent_id,
        detail,
        first_prompt,
    )))
}

/// 把会话详情投影成契约的 `Session`：只填 `Session` 已声明的字段。
///
/// `parentID` 取子代理元数据里校验过的父会话；其余统计字段来自会话详情。契约里的 `status`
/// 是实例忙闲（`busy`/`idle`/`requires_action`），终态不是它的取值，这里不填。
fn session_projection(
    child_session_id: &str,
    parent_id: &SessionId,
    detail: SessionResponse,
    first_prompt: Option<String>,
) -> Session {
    let time = detail.info.time;
    let metadata = (!detail.metadata.is_empty()).then(|| {
        detail
            .metadata
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    });
    Session {
        id: child_session_id.to_owned(),
        // `slug` 在契约里是必填字符串；用会话 ID 派生的短标识填充。
        slug: session_slug(child_session_id),
        project_id: detail.info.project_id,
        workspace_id: None,
        directory: detail.info.directory.to_string_lossy().into_owned(),
        path: None,
        parent_id: Some(parent_id.to_string()),
        // 本端点只列子代理会话：形态取会话详情记录的值（转录在父会话目录 `subagents/` 下即 `parent`）。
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
        first_prompt,
        custom_title: None,
        git_branch: None,
        // `tag` 在契约里是可空值：有标签时 `Some(Some(_))`，没有标签时省略整个键。
        tag: detail.tag.map(Some),
        status: None,
        active_prompt_id: None,
        active_message_id: None,
        file_size: detail.file_size.map(|size| size as f64),
        message_count: detail.message_count.map(|count| count as f64),
    }
}

/// 读一份子代理元数据；缺失或损坏都跳过该会话，损坏时记一条告警。
///
/// 元数据损坏不返回 500：整份响应仍然可以列出其余子代理，单个损坏文件不该让列表整体不可用。
async fn read_metadata(
    metadata_store: &dyn SubagentMetadataStore,
    location: &SubagentMetadataLocation,
) -> Option<SubagentMetadata> {
    match metadata_store.read_metadata(location).await {
        Ok(Some(metadata)) => Some(metadata),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                agent_id = %location.agent_id,
                code = error.code(),
                "the subagent metadata of a child session could not be read; the session is skipped"
            );
            None
        }
    }
}

/// 取父会话标识：优先用元数据里的 `parentID`，旧元数据缺失时回退到会话自身的父会话。
///
/// 两种来源都必须等于请求里的父会话；不一致说明文件被移动或损坏，跳过该会话而不是返回一个
/// 归属可疑的视图。
fn resolve_parent_id<'a>(
    metadata: &'a SubagentMetadata,
    listed: &'a SessionResponse,
    parent_session_id: &'a SessionId,
) -> Option<&'a SessionId> {
    let recorded = metadata
        .parent_session_id
        .as_ref()
        .or(listed.info.parent_id.as_ref())?;
    if recorded != parent_session_id {
        tracing::warn!(
            agent_id = %listed.info.id,
            "the subagent metadata names a different parent session; the session is skipped"
        );
        return None;
    }
    Some(recorded)
}

/// 读首个用户提示；会话元数据服务缺席、读取失败或值不是非空字符串时返回 `None`。
///
/// 服务按请求解析：会话元数据由会话插件发布，挂载顺序早于本插件，但这里仍不缓存，
/// 以免本插件代次活过上游插件的一次重挂载。
async fn first_prompt(generation: &Generation, session_id: &SessionId) -> Option<String> {
    let service = generation.root.get::<SessionMetaService>().ok()?;
    let log_session_id = session_id.to_string();
    let requested = session_id.clone();
    let read = service
        .call_async(
            move |service, _| async move { service.api.get_session_metas(&requested).await },
        )
        .await;
    let snapshot = match read {
        Ok(Ok(snapshot)) => snapshot,
        // 上游错误正文可能带本机路径与文件片段，这里只记"读不到这个事实"。
        Ok(Err(_)) | Err(_) => {
            tracing::warn!(
                session_id = %log_session_id,
                "the session metadata of a child session could not be read; firstPrompt is omitted"
            );
            return None;
        }
    };
    let key = (TITLE_PLUGIN_NAME.to_owned(), FIRST_PROMPT.to_owned());
    match snapshot.get(&key) {
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// 下级会话查询失败按稳定错误码映射：能力缺席 `service_unavailable`，不存在 `not_found`，
/// 入参非法 `invalid_request`，落盘失败 `server_error`。
fn fork_error(error: ForkError) -> ApiError {
    match error {
        ForkError::Unsupported => {
            unavailable("the session service does not support child session queries")
        }
        ForkError::SessionNotFound => ApiError::not_found("session.not_found", "session not found"),
        ForkError::AnchorNotFound => {
            ApiError::not_found("session.not_found", "child session not found")
        }
        ForkError::InvalidInput(_) => invalid_request("invalid session id"),
        ForkError::Persistence(_) => internal("child sessions could not be read"),
    }
}

/// 会话详情读取失败：入参非法与不存在按可修正问题报，其余按服务不可用。
fn session_error(error: SessionError) -> ApiError {
    match error {
        SessionError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        SessionError::InvalidInput(_) => invalid_request("invalid session id"),
        _ => unavailable("the session service could not read a child session"),
    }
}

/// 请求未携带宿主鉴别出的调用者身份。
fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
    .expect("401 allows the unauthorized category")
    .with_error_code("session.unauthorized")
}

fn invalid_request(detail: &str) -> ApiError {
    ApiError::invalid_request("session.invalid_request", detail)
}

fn internal(detail: &str) -> ApiError {
    ApiError::internal(detail).with_error_code("session.server_error")
}

/// 服务能力缺席或代次退役时的固定错误：`detail` 是一句稳定说明，调用方按状态码与错误码分流。
fn unavailable(detail: &str) -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        detail,
    )
    .expect("503 allows service_unavailable")
    .with_error_code("session.unavailable")
}
