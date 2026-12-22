//! V2 会话更新只在此做协议和调用方转换。模型校验、默认值解析与持久化由选模插件负责。
use super::super::session::{
    SessionProjection, invalid_request, model_selection_unavailable, session_error,
    session_projection,
};
use agent_plugin_http::{ApiError, ApiErrorCode, StatusCode};
use context_management_contracts::session::{SessionError, service::SessionService};
use cordis_plugin_sdk::Context;
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::session::SessionModel;
use model_access_contracts::ModelSelectionError;
use model_selection_contracts::{SessionModelTarget, SessionModelUpdate, TranscriptModelSelector};
use serde_json::json;

pub(super) async fn apply(
    sessions: &SessionService,
    context: &Context,
    id: SessionId,
    principal: Option<RequestPrincipal>,
    native: bool,
    target: Option<SessionModelTarget>,
) -> Result<SessionProjection, ApiError> {
    let routes = match principal {
        Some(RequestPrincipal::Launcher) => None,
        Some(RequestPrincipal::Device { owner_id }) if native => {
            Some(ModelRouteScope::new(owner_id, None))
        }
        Some(RequestPrincipal::Device { .. }) => return Err(session_error(SessionError::NotFound)),
        None => {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                ApiErrorCode::Unauthorized,
                "session model update requires authentication",
            )
            .expect("unauthorized supports HTTP 401"));
        }
    };
    let target = target.map(|target| ModelRef {
        // 空接入标识由模型目录按模型 ID 解析，沿用已有选模语义。
        provider_id: (!target.provider_id.is_empty()).then_some(target.provider_id),
        model_id: target.id,
    });
    let selector = context
        .get::<TranscriptModelSelector>()
        .map_err(|_| model_selection_unavailable())?;
    let lookup = id.clone();
    let SessionModelUpdate {
        model: selected,
        sync,
    } = selector
        .call_async(move |service, _| async move {
            service.0.update_session(&lookup, routes, target).await
        })
        .await
        .map_err(|_| model_selection_unavailable())?
        .map_err(selection_error)?;
    let provider = selected
        .provider_id
        .ok_or_else(model_selection_unavailable)?;
    let session = sessions.api.get_session(&id).await.map_err(session_error)?;
    let mut response = session_projection(session);
    response.session.model = Some(SessionModel {
        provider_id: provider,
        id: selected.model_id,
        variant: None,
    });
    if let Some(sync) = sync {
        response
            .session
            .metadata
            .get_or_insert_with(Default::default)
            .insert("model_sync".into(), json!(sync));
    }
    Ok(response)
}

fn selection_error(error: ModelSelectionError) -> ApiError {
    match error {
        ModelSelectionError::SessionNotFound => session_error(SessionError::NotFound),
        ModelSelectionError::ModelUnavailable => invalid_request("model is not available"),
        ModelSelectionError::Unavailable => model_selection_unavailable(),
        ModelSelectionError::Conflict => conflict("session does not accept model changes"),
        ModelSelectionError::RecoveryRequired => conflict("session requires recovery"),
    }
}

fn conflict(message: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, ApiErrorCode::Conflict, message)
        .expect("conflict supports HTTP 409")
}
