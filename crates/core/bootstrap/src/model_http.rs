//! HTTP projection of the deployment model catalog and session selection.

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    write_json::WriteJson,
};
use agent_runtime_contracts::TurnAdmissionScope;
use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_model_custom::provider_store::DeclaredCandidate;
use core_contracts::{ModelRef, ModelRouteScope};
use core_wire::{
    DefaultModelPreferenceResponse, ModelReference, ProviderConfigModel, ProviderConfigProvider,
    ProviderConfigProvidersResult, SelectSessionModelRequest, SessionModelSelection,
    SessionModelSelectionResponse, SetDefaultModelRequest,
};
use model_access_contracts::services::LlmRuntime;
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};
use serde::Deserialize;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "../tests/unit/model_http/tests.rs"]
mod tests;

pub(crate) const CATALOG_PATH: &str = "/api/v2/config/providers";
pub(crate) const SELECTION_PATH: &str = "/api/v1/sessions/{session_id}/model";
pub(crate) const DEFAULT_MODEL_PATH: &str = "/api/v1/preferences/default-model";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogQuery {
    directory: Option<String>,
    workspace: Option<String>,
    // 兼容现有调用方。打开目录时按 TTL 刷新，不强制绕过缓存。
    #[serde(default, rename = "refresh")]
    _refresh: bool,
}

pub(crate) async fn get_catalog(
    State(state): State<ServerState>,
    headers: HeaderMap,
    query: Result<Query<CatalogQuery>, QueryRejection>,
) -> Response {
    let authorization_state = state.clone();
    let authorized = tokio::task::spawn_blocking(move || {
        let identity = provider_read_identity(&authorization_state, &headers)?;
        let Query(query) = query.map_err(|_| ModelHttpError::InvalidSelector)?;
        authorize_model_catalog_scope(
            &authorization_state,
            identity.session_owner(),
            query.workspace.as_deref(),
            query.directory.as_deref(),
        )
    })
    .await;
    let scope = match authorized {
        Ok(Ok(scope)) => scope,
        Ok(Err(error)) => return error.into_response(),
        Err(_) => return ModelHttpError::Unavailable.into_response(),
    };
    if state.model_catalog().is_none() {
        return ModelHttpError::Unavailable.into_response();
    }
    if let Some(models) = &state.active_custom_models {
        models.refresh_if_expired().await;
    }
    if let (Some(scope), Some(refresh)) = (&scope, &state.model_settings_refresh) {
        refresh(scope.clone()).await;
    }
    let result = tokio::task::spawn_blocking(move || {
        let catalog = state.model_catalog().ok_or(ModelHttpError::Unavailable)?;
        let project = |declared| project_catalog(catalog, scope.as_ref(), declared);
        match &state.model_provider_management {
            Some(management) => management
                .with_catalog_declarations(scope.as_ref(), project)
                .map_err(|_| ModelHttpError::Unavailable),
            None => Ok(project(BTreeMap::new())),
        }
    })
    .await;
    match result {
        Ok(Ok(result)) => ([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => ModelHttpError::Unavailable.into_response(),
    }
}

fn project_catalog(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    mut declared: BTreeMap<String, DeclaredCandidate>,
) -> ProviderConfigProvidersResult {
    let mut default = BTreeMap::new();
    let mut providers: Vec<_> = scope
        .map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope))
        .into_iter()
        .map(|provider| {
            default.insert(provider.id.clone(), provider.default_model);
            declared.remove(&provider.id);
            ProviderConfigProvider {
                id: provider.id,
                name: provider.name,
                env: Vec::new(),
                options: Default::default(),
                models: provider
                    .models
                    .into_iter()
                    .map(|id| (id, ProviderConfigModel::default()))
                    .collect(),
            }
        })
        .collect();
    providers.extend(declared.into_iter().filter_map(|(provider_id, provider)| {
        if provider.model_ids.is_empty() {
            return None;
        }
        let reason = provider.unavailable_reason.code();
        Some(ProviderConfigProvider {
            name: provider_id.clone(),
            id: provider_id,
            env: Vec::new(),
            options: Default::default(),
            models: provider
                .model_ids
                .into_iter()
                .map(|id| {
                    (
                        id,
                        ProviderConfigModel {
                            disabled: Some(true),
                            disabled_reason: Some(reason.to_owned()),
                        },
                    )
                })
                .collect(),
        })
    }));
    ProviderConfigProvidersResult { providers, default }
}

pub(crate) fn authorize_model_catalog_scope(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<ModelRouteScope>, ModelHttpError> {
    let Some((scope, root)) = resolve_model_workspace(state, owner, workspace, directory)? else {
        return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
    };
    load_workspace_settings(state, &scope, &root).map_err(|_| ModelHttpError::Unavailable)?;
    Ok(Some(scope))
}

pub(crate) fn resolve_model_workspace(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<(ModelRouteScope, String)>, ModelHttpError> {
    if workspace.is_none() && directory.is_none() {
        return Ok(None);
    }
    if workspace.is_some_and(|id| !valid_selector(id))
        || directory.is_some_and(|path| {
            !valid_selector(path) || path.split(['/', '\\']).any(|segment| segment == "..")
        })
    {
        return Err(ModelHttpError::InvalidSelector);
    }
    let store = state.storage.as_ref().ok_or(ModelHttpError::Unavailable)?;
    let scope = store
        .model_workspace_scope(admission_scope(owner), workspace, directory)
        .map_err(|_| ModelHttpError::Unavailable)?
        .ok_or(ModelHttpError::WorkspaceNotFound)?;
    Ok(Some(scope))
}

pub(crate) fn load_session_model_scope(
    state: &ServerState,
    session_id: &str,
    identity: TurnAdmissionScope<'_>,
) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
    let Some(store) = state.storage.as_ref() else {
        return Ok(None);
    };
    let (scope, root) = store
        .model_session_scope(session_id, identity)
        .map_err(|_| ModelSelectionError::Unavailable)?
        .ok_or(ModelSelectionError::SessionNotFound)?;
    load_workspace_settings(state, &scope, &root)?;
    Ok(Some(scope))
}

pub(crate) fn load_workspace_settings(
    state: &ServerState,
    scope: &ModelRouteScope,
    stored_root: &str,
) -> Result<(), ModelSelectionError> {
    let Some(load) = state.model_settings_loader.as_ref() else {
        return Ok(());
    };
    // Legacy sessions live in a synthetic deployment workspace.
    if stored_root == "." && scope.workspace_id.as_deref() == Some("workspace-local") {
        return Ok(());
    }
    let root = std::path::Path::new(stored_root);
    if !root.is_absolute() {
        return Err(ModelSelectionError::Unavailable);
    }
    let root = root
        .canonicalize()
        .map_err(|_| ModelSelectionError::Unavailable)?;
    if !root.is_dir() {
        return Err(ModelSelectionError::Unavailable);
    }
    load(scope, &root).map_err(|_| ModelSelectionError::Unavailable)?;
    Ok(())
}

fn valid_selector(value: &str) -> bool {
    value.len() <= 4096 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

pub(crate) fn identify_other_scope(
    state: &ServerState,
    headers: &HeaderMap,
) -> Option<RequestIdentity> {
    [
        TokenScope::Read,
        TokenScope::ProvidersRead,
        TokenScope::ProvidersWrite,
        TokenScope::Write,
        TokenScope::Approve,
        TokenScope::PluginManage,
        TokenScope::ProfileManage,
    ]
    .into_iter()
    .find_map(|scope| state.identify(headers, scope))
}

pub(crate) fn missing_catalog_scope() -> Response {
    ModelHttpError::MissingCatalogScope.into_response()
}

fn provider_read_identity(
    state: &ServerState,
    headers: &HeaderMap,
) -> Result<RequestIdentity, ModelHttpError> {
    state
        .identify(headers, TokenScope::ProvidersRead)
        .ok_or_else(|| {
            if identify_other_scope(state, headers).is_some() {
                ModelHttpError::MissingCatalogScope
            } else {
                ModelHttpError::Unauthorized
            }
        })
}

pub(crate) async fn select_model(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(request): WriteJson<SelectSessionModelRequest>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let identity = state
            .identify(&headers, TokenScope::Write)
            .ok_or(ModelHttpError::Unauthorized)?;
        let scope = identity.admission_scope();
        load_session_model_scope(&state, &session_id, scope)?;
        let selector = state.model_selector().ok_or(ModelHttpError::Unavailable)?;
        let model = match request.selection {
            SessionModelSelection::Fixed { model } => {
                let model = model_ref(model);
                selector.select_for_session(&session_id, scope, &model)?;
                model
            }
            SessionModelSelection::Default => selector.restore_default(&session_id, scope)?,
        };
        Ok(Json(SessionModelSelectionResponse {
            model_selection: model_reference(model),
        })
        .into_response())
    })
    .await;
    model_result(result)
}

pub(crate) fn session_selection(
    state: &ServerState,
    session_id: &str,
    owner: Option<&str>,
) -> Result<Option<ModelReference>, ModelSelectionError> {
    state
        .model_selector()
        .map(|selector| {
            load_session_model_scope(state, session_id, admission_scope(owner))?;
            selector
                .current(session_id, admission_scope(owner))
                .map(|choice| model_reference(choice.model))
        })
        .transpose()
}

pub(crate) async fn get_default_model(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let identity = provider_read_identity(&state, &headers)?;
        let catalog = state.model_catalog().ok_or(ModelHttpError::Unavailable)?;
        let selector = state.model_selector().ok_or(ModelHttpError::Unavailable)?;
        let model = selector.default_preference(identity.admission_scope())?;
        Ok(default_model_response(model, Some(catalog)))
    })
    .await;
    model_result(result)
}

pub(crate) async fn set_default_model(
    State(state): State<ServerState>,
    headers: HeaderMap,
    WriteJson(request): WriteJson<SetDefaultModelRequest>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let identity = state
            .identify(&headers, TokenScope::Write)
            .ok_or(ModelHttpError::Unauthorized)?;
        let selector = state.model_selector().ok_or(ModelHttpError::Unavailable)?;
        let model = request.model.map(model_ref);
        selector.set_default(identity.admission_scope(), model.as_ref())?;
        let catalog = state
            .identify(&headers, TokenScope::ProvidersRead)
            .and_then(|_| state.model_catalog());
        Ok(default_model_response(model, catalog))
    })
    .await;
    model_result(result)
}

fn default_model_response(model: Option<ModelRef>, catalog: Option<&LlmRuntime>) -> Response {
    let deployment_default = catalog
        .and_then(LlmRuntime::effective_default)
        .map(model_reference);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(DefaultModelPreferenceResponse {
            model: model.map(model_reference),
            deployment_default,
        }),
    )
        .into_response()
}

fn model_ref(model: ModelReference) -> ModelRef {
    ModelRef {
        provider_id: model.provider_id,
        model_id: model.model_id,
    }
}

fn model_reference(model: ModelRef) -> ModelReference {
    ModelReference {
        provider_id: model.provider_id,
        model_id: model.model_id,
    }
}

fn admission_scope(owner: Option<&str>) -> TurnAdmissionScope<'_> {
    owner.map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner)
}

fn model_result(
    result: Result<Result<Response, ModelHttpError>, tokio::task::JoinError>,
) -> Response {
    match result {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => error.into_response(),
        Err(_) => ModelHttpError::Unavailable.into_response(),
    }
}

pub(crate) enum ModelHttpError {
    Unauthorized,
    MissingCatalogScope,
    InvalidSelector,
    WorkspaceNotFound,
    SessionNotFound,
    UnknownModel,
    Conflict,
    RecoveryRequired,
    Unavailable,
}

impl From<ModelSelectionError> for ModelHttpError {
    fn from(error: ModelSelectionError) -> Self {
        match error {
            ModelSelectionError::SessionNotFound => Self::SessionNotFound,
            ModelSelectionError::ModelUnavailable => Self::UnknownModel,
            ModelSelectionError::Conflict => Self::Conflict,
            ModelSelectionError::RecoveryRequired => Self::RecoveryRequired,
            ModelSelectionError::Unavailable => Self::Unavailable,
        }
    }
}

impl IntoResponse for ModelHttpError {
    fn into_response(self) -> Response {
        use StatusCode as Status;
        let (status, code, detail) = match self {
            Self::Unauthorized => (
                Status::UNAUTHORIZED,
                "permission_denied",
                "Bearer token required",
            ),
            Self::MissingCatalogScope => (
                Status::FORBIDDEN,
                "auth.scope_insufficient",
                "providers:read is required",
            ),
            Self::InvalidSelector => (
                Status::BAD_REQUEST,
                "config.invalid_request",
                "invalid provider catalog query",
            ),
            Self::WorkspaceNotFound => (Status::NOT_FOUND, "not_found", "workspace not found"),
            Self::SessionNotFound => (Status::NOT_FOUND, "not_found", "session not found"),
            Self::UnknownModel => (
                Status::BAD_REQUEST,
                "validation",
                "model is not available in the catalog",
            ),
            Self::Conflict => (
                Status::CONFLICT,
                "conflict",
                "session does not accept model changes",
            ),
            Self::RecoveryRequired => (
                Status::CONFLICT,
                "session_recovery_required",
                "session requires recovery",
            ),
            Self::Unavailable => (
                Status::SERVICE_UNAVAILABLE,
                "unavailable",
                "model service is unavailable",
            ),
        };
        let mut response = (
            status,
            Json(
                ErrorResponse::new(code, detail, status == Status::SERVICE_UNAVAILABLE)
                    .with_status(status),
            ),
        )
            .into_response();
        if status == Status::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
        }
        response
    }
}
