//! `session-media` 的 v2 HTTP 端点：
//!
//! - `GET /api/v2/session/{sessionID}/media`：列出会话媒体元信息；
//! - `GET /api/v2/session/{sessionID}/media/{type}/{mediaID}`：读取一条媒体元信息。
//!
//! 入参与响应形状取自 `core-openapi` 的 `session.media.list` / `session.media.get`。本模块只做
//! URI 与 DTO 映射；媒体存在性、类型校验与错误分类由 `SessionMedia` 负责。

use std::io;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session_media::{
    MediaError, MediaFilter, MediaMeta, SessionMediaApi,
};
use cordis_plugin_sdk::PluginRunContext;
use cordis_plugin_sdk::ServiceRef;
use core_openapi::v2::session::{
    SessionMediaGetPath, SessionMediaItem, SessionMediaListPath, SessionMediaListQuery,
    SessionMediaListResponse,
};

use super::super::session_view::check_session_id;
use crate::codeagent::session_media::SessionMedia;
use crate::codeagent::session_media::path::{media_type_name, parse_media_type};

const LIST_ROUTE: &str = "/api/v2/session/{sessionID}/media";
const GET_ROUTE: &str = "/api/v2/session/{sessionID}/media/{type}/{mediaID}";

/// 把两个端点注册到当前运行代次的路由表。
pub(super) fn register(
    context: &PluginRunContext,
    http: &HttpRegistrar,
    media: SessionMedia,
) -> io::Result<()> {
    // 会话服务可选：它在场时先按会话存在性给 404，缺席时退化为媒体存储自己的文件系统判据。
    let sessions = context.get::<SessionService>().ok();
    http.register(context, Method::GET, LIST_ROUTE, {
        let media = media.clone();
        let sessions = sessions.clone();
        move |Path(path): Path<SessionMediaListPath>, Query(query): Query<SessionMediaListQuery>| {
            let media = media.clone();
            let sessions = sessions.clone();
            async move { list_media(media, sessions, path.session_id, query).await }
        }
    })?;
    http.register(context, Method::GET, GET_ROUTE, {
        let media = media.clone();
        let sessions = sessions.clone();
        move |Path(path): Path<SessionMediaGetPath>| {
            let media = media.clone();
            let sessions = sessions.clone();
            async move {
                get_media(
                    media,
                    sessions,
                    path.session_id,
                    path.media_type,
                    path.media_id,
                )
                .await
            }
        }
    })?;
    Ok(())
}

/// 会话不存在时返回 404：媒体是会话的附属资源，孤儿会话目录不能让列表看起来「存在但为空」。
///
/// 会话服务缺席或判定失败时不拦（媒体存储自己的文件系统判据仍在），避免把服务故障变成 404。
async fn reject_absent_session(
    sessions: Option<&ServiceRef<SessionService>>,
    session_id: &SessionId,
) -> Result<(), ApiError> {
    let Some(sessions) = sessions else {
        return Ok(());
    };
    let sid = session_id.clone();
    let exists = sessions
        .call_async(move |service, _| async move {
            if !service.api.session_exists(&sid).await? {
                return Ok::<bool, context_management_contracts::session::SessionError>(false);
            }
            let _ = service.api.open_session(&sid, None, None).await;
            Ok(true)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(true);
    if exists {
        return Ok(());
    }
    Err(ApiError::not_found(
        "session.not_found",
        "session not found",
    ))
}

async fn list_media(
    media: SessionMedia,
    sessions: Option<ServiceRef<SessionService>>,
    session_id: String,
    query: SessionMediaListQuery,
) -> Result<Json<SessionMediaListResponse>, ApiError> {
    check_session_id(&session_id)?;
    reject_absent_session(sessions.as_ref(), &SessionId::from(session_id.clone())).await?;
    let media_type = match query.media_type.as_deref() {
        Some(value) => Some(parse_media_type(value).map_err(media_error)?),
        None => None,
    };
    let limit = match query.limit {
        Some(value) if value > 0 => Some(usize::try_from(value).map_err(|_| {
            ApiError::invalid_request("session.media.invalid_request", "invalid limit")
        })?),
        Some(_) => {
            return Err(ApiError::invalid_request(
                "session.media.invalid_request",
                "limit must be positive",
            ));
        }
        None => None,
    };
    let filter = MediaFilter {
        media_type,
        subtype: query.subtype,
        limit,
        ..MediaFilter::default()
    };
    let metas = media
        .list_media(Some(&SessionId::from(session_id)), &filter)
        .await
        .map_err(media_error)?;
    Ok(Json(SessionMediaListResponse {
        items: metas.iter().map(item).collect(),
    }))
}

async fn get_media(
    media: SessionMedia,
    sessions: Option<ServiceRef<SessionService>>,
    session_id: String,
    media_type: String,
    media_id: String,
) -> Result<Json<SessionMediaItem>, ApiError> {
    check_session_id(&session_id)?;
    reject_absent_session(sessions.as_ref(), &SessionId::from(session_id.clone())).await?;
    let path = format!("session-media://{session_id}/{media_type}/{media_id}");
    let meta = media
        .get_media(&SessionId::from(session_id), &path)
        .await
        .map_err(media_error)?;
    Ok(Json(item(&meta)))
}

fn item(meta: &MediaMeta) -> SessionMediaItem {
    SessionMediaItem {
        path: meta.path.0.clone(),
        media_type: media_type_name(meta.media_type).to_owned(),
        subtype: meta.subtype.clone(),
        size_bytes: meta.size_bytes as f64,
        created_at_ms: meta.created_at_ms as f64,
        updated_at_ms: meta.updated_at_ms as f64,
    }
}

fn media_error(error: MediaError) -> ApiError {
    match error {
        MediaError::InvalidSessionId
        | MediaError::InvalidType(_)
        | MediaError::InvalidPath(_)
        | MediaError::InvalidId(_)
        | MediaError::InvalidSubtype(_)
        | MediaError::Rejected(_) => {
            ApiError::invalid_request("session.media.invalid_request", error.to_string())
        }
        MediaError::NotFound => ApiError::not_found("session.media.not_found", "media not found"),
        other => ApiError::internal(other.to_string()),
    }
}
