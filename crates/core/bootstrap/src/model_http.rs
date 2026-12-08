//! HTTP projection of the deployment model catalog and session selection.

use crate::{
    ErrorResponse, RequestIdentity, ServerState,
    device_credentials::TokenScope,
    model_scope::{
        ModelCatalogScope, ModelScopeError, authorize_desktop_catalog_scope,
        authorize_model_catalog, authorize_session_catalog_scope, load_session_model_scope,
    },
    write_json::WriteJson,
};
use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_model_custom::{
    CatalogRefreshOutcome,
    provider_store::{CandidateUnavailable, DeclaredCandidate, DeclaredProviderInfo},
};
use codeagent_plugin_model_selection::TranscriptModelError;
use core_contracts::sse_event::EventAppendInput;
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_wire::responses::config::{
    ProviderConfigProvidersResult, ProviderInfo, ProviderInfoModelsValue, ProviderInfoSource,
    ProviderInfoStatus,
};
use core_wire::{
    DefaultModelPreferenceResponse, ModelReference, SelectSessionModelRequest,
    SessionModelSelection, SessionModelSelectionResponse, SetDefaultModelRequest,
};
use model_access_contracts::services::LlmRuntime;
use model_access_contracts::{ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path as FsPath, PathBuf},
};
use tokio::time::Instant;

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
    #[serde(default)]
    refresh: bool,
}

pub(crate) async fn get_catalog(
    State(state): State<ServerState>,
    headers: HeaderMap,
    query: Result<Query<CatalogQuery>, QueryRejection>,
) -> Response {
    catalog_response(state, headers, query, false).await
}

pub(crate) async fn get_v2_catalog(
    State(state): State<ServerState>,
    headers: HeaderMap,
    query: Result<Query<CatalogQuery>, QueryRejection>,
) -> Response {
    catalog_response(state, headers, query, true).await
}

async fn catalog_response(
    state: ServerState,
    headers: HeaderMap,
    query: Result<Query<CatalogQuery>, QueryRejection>,
    is_v2: bool,
) -> Response {
    let authorization_state = state.clone();
    let authorized = tokio::task::spawn_blocking(move || {
        let (catalog_identity, desktop_identity) =
            match provider_read_identity(&authorization_state, &headers) {
                Ok(identity) => {
                    let desktop = is_v2
                        && ((authorization_state.auth_token.is_some()
                            && matches!(identity, RequestIdentity::Launcher))
                            || authorization_state.is_native_resident_client(&identity, &headers));
                    let desktop_identity = desktop.then(|| identity.clone());
                    (Ok(identity), desktop_identity)
                }
                Err(ModelHttpError::MissingCatalogScope) if is_v2 => {
                    let identity = authorization_state
                        .identify(&headers, TokenScope::Read)
                        .filter(|identity| {
                            authorization_state.is_native_resident_client(identity, &headers)
                        })
                        .ok_or(ModelHttpError::MissingCatalogScope)?;
                    (Err(ModelHttpError::MissingCatalogScope), Some(identity))
                }
                Err(error) => return Err(error),
            };
        let query = match query {
            Ok(Query(query)) => query,
            Err(_) => {
                return Err(catalog_identity
                    .err()
                    .unwrap_or(ModelHttpError::InvalidSelector));
            }
        };
        let force_refresh = is_v2 && query.refresh;
        if force_refresh && catalog_identity.is_err() {
            return Err(ModelHttpError::MissingCatalogScope);
        }
        if let Some(identity) = desktop_identity
            && query.workspace.is_none()
            && let Some(directory) = query.directory.as_deref()
            && let Some(bin) = authorization_state.desktop_install_bin.as_deref()
            && let Some(canonical) = bin.to_str()
            && FsPath::new(directory).is_absolute()
            && FsPath::new(directory)
                .canonicalize()
                .is_ok_and(|path| path == bin)
        {
            let scope = authorize_desktop_catalog_scope(
                &authorization_state,
                identity.session_owner(),
                directory,
                canonical,
            )?;
            return Ok((scope, Some(identity), force_refresh));
        }
        let identity = catalog_identity?;
        let scope = if is_v2
            && authorization_state.auth_token.is_some()
            && matches!(identity, RequestIdentity::Launcher)
            && query.workspace.is_none()
            && let Some(directory) = query.directory.as_deref()
        {
            authorize_session_catalog_scope(&authorization_state, directory)?
        } else {
            authorize_model_catalog(
                &authorization_state,
                identity.session_owner(),
                query.workspace.as_deref(),
                query.directory.as_deref(),
            )?
        };
        Ok((scope, is_v2.then_some(identity), force_refresh))
    })
    .await;
    let (scope, selection_identity, force_refresh) = match authorized {
        Ok(Ok(projection)) => projection,
        Ok(Err(error)) => return error.into_response(),
        Err(_) => return ModelHttpError::Unavailable.into_response(),
    };
    if state.model_catalog().is_none() {
        return ModelHttpError::Unavailable.into_response();
    }
    if !force_refresh {
        refresh_catalog(&state, scope.scope.as_ref(), None).await;
    }
    let refresh_state = state.clone();
    let ModelCatalogScope { scope, directory } = scope;
    let refresh_scope = scope.clone();
    let result = tokio::task::spawn_blocking(move || {
        let catalog = state.model_catalog().ok_or(ModelHttpError::Unavailable)?;
        let project = |declared| project_catalog(catalog, scope.as_ref(), declared, is_v2);
        let mut response = match &state.model_provider_management {
            Some(management) => management
                .with_catalog_declarations(scope.as_ref(), project)
                .map_err(|_| ModelHttpError::Unavailable),
            None => Ok(project(BTreeMap::new())),
        }?;
        // V2 clients follow this map entry to the effective model for a new session.
        if let Some(identity) = selection_identity
            && !response.default.contains_key("default")
            && let Some(selector) = state.model_selector()
        {
            match codeagent_plugin_cac_llm::initial_transcript_model(
                catalog,
                selector,
                identity.admission_scope(),
                scope.as_ref(),
            ) {
                Ok(model)
                    if response.providers.iter().any(|provider| {
                        provider.id == model.provider_id
                            && provider.models.contains_key(&model.model_id)
                    }) =>
                {
                    response
                        .default
                        .insert("default".into(), model.provider_id.clone());
                    response.default.insert(model.provider_id, model.model_id);
                }
                Ok(_) | Err(ModelSelectionError::ModelUnavailable) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok::<_, ModelHttpError>(response)
    })
    .await;
    match result {
        Ok(Ok(result)) => {
            if force_refresh {
                let requested_at = Instant::now();
                tokio::spawn(async move {
                    if refresh_catalog(&refresh_state, refresh_scope.as_ref(), Some(requested_at))
                        .await
                        .published
                        && let Some(bus) = refresh_state.sse_event_bus()
                    {
                        let mut payload = serde_json::Map::new();
                        if let Some(directory) = directory {
                            payload.insert("directory".into(), Value::String(directory));
                        }
                        let _ = bus.append(EventAppendInput::new(
                            "providers.refreshed",
                            None,
                            payload.into(),
                        ));
                    }
                });
            }
            ([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response()
        }
        Ok(Err(error)) => error.into_response(),
        Err(_) => ModelHttpError::Unavailable.into_response(),
    }
}

async fn refresh_catalog(
    state: &ServerState,
    scope: Option<&ModelRouteScope>,
    requested_at: Option<Instant>,
) -> CatalogRefreshOutcome {
    let deployment = async {
        match &state.active_custom_models {
            Some(models) => models.refresh_catalog(requested_at).await,
            None => CatalogRefreshOutcome::default(),
        }
    };
    let project = async {
        match (scope, &state.model_settings_refresh) {
            (Some(scope), Some(refresh)) => refresh(scope.clone(), requested_at).await,
            _ => CatalogRefreshOutcome::default(),
        }
    };
    let (deployment, project) = tokio::join!(deployment, project);
    [deployment, project].into_iter().collect()
}

/// Resolves the bundled TUI location from the executable layout or the host's launch override.
pub(crate) fn desktop_install_bin() -> Option<PathBuf> {
    let name = format!("codeagent-tui{}", std::env::consts::EXE_SUFFIX);
    let executable =
        match std::env::var_os("CODEAGENT_TUI_EXECUTABLE").filter(|path| !path.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => std::env::current_exe()
                .ok()?
                .with_file_name("tui")
                .join(&name),
        };
    let executable = executable.canonicalize().ok()?;
    let tui_dir = executable.parent()?;
    let bin = tui_dir.parent()?;
    (executable.is_file()
        && executable
            .file_name()?
            .to_str()?
            .eq_ignore_ascii_case(&name)
        && tui_dir.file_name()?.to_str()?.eq_ignore_ascii_case("tui")
        && bin.file_name()?.to_str()?.eq_ignore_ascii_case("bin"))
    .then(|| bin.to_path_buf())
}

fn project_catalog(
    catalog: &LlmRuntime,
    scope: Option<&ModelRouteScope>,
    mut declared: BTreeMap<String, DeclaredCandidate>,
    is_v2: bool,
) -> ProviderConfigProvidersResult {
    let active = scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    let mut default = BTreeMap::new();
    let mut providers: Vec<_> = active
        .into_iter()
        .map(|provider| {
            let declaration = declared.remove(&provider.id);
            default.insert(provider.id.clone(), provider.default_model);
            let models = provider
                .models
                .into_iter()
                .map(|model_id| {
                    let capabilities = is_v2
                        .then(|| {
                            catalog.model_capabilities_for(
                                scope,
                                &ModelRef {
                                    provider_id: provider.id.clone(),
                                    model_id: model_id.clone(),
                                },
                            )
                        })
                        .flatten()
                        .unwrap_or_default();
                    (
                        model_id,
                        ProviderInfoModelsValue {
                            max_context_tokens: capabilities.context_window.map(f64::from),
                            max_input_tokens: capabilities.max_input_tokens.map(f64::from),
                            additional_properties: BTreeMap::new(),
                        },
                    )
                })
                .collect();
            catalog_provider(
                provider.id,
                provider.name,
                models,
                is_v2,
                declaration.map(|entry| entry.catalog),
                ProviderInfoStatus::Available,
            )
        })
        .collect();
    providers.extend(declared.into_iter().filter_map(|(provider_id, provider)| {
        if !is_v2 && provider.model_ids.is_empty() {
            return None;
        }
        let status = match provider.unavailable_reason {
            CandidateUnavailable::Disabled => ProviderInfoStatus::Disabled,
            CandidateUnavailable::MissingCredential => ProviderInfoStatus::MissingAuth,
            _ => ProviderInfoStatus::Error,
        };
        let reason = provider.unavailable_reason.code();
        let models = provider
            .model_ids
            .into_iter()
            .map(|id| {
                (
                    id,
                    ProviderInfoModelsValue {
                        max_context_tokens: None,
                        max_input_tokens: None,
                        additional_properties: BTreeMap::from([
                            ("disabled".into(), Value::Bool(true)),
                            ("disabled_reason".into(), Value::String(reason.into())),
                        ]),
                    },
                )
            })
            .collect();
        Some(catalog_provider(
            provider_id.clone(),
            provider_id,
            models,
            is_v2,
            Some(provider.catalog),
            status,
        ))
    }));
    ProviderConfigProvidersResult { providers, default }
}

fn catalog_provider(
    id: String,
    name: String,
    models: BTreeMap<String, ProviderInfoModelsValue>,
    is_v2: bool,
    declared: Option<DeclaredProviderInfo>,
    status: ProviderInfoStatus,
) -> ProviderInfo {
    let mut provider = ProviderInfo {
        id,
        name,
        env: Vec::new(),
        options: BTreeMap::new(),
        models,
        source: None,
        key: None,
        status: None,
        read_only: None,
    };
    if !is_v2 {
        return provider;
    }
    provider.status = Some(status);
    let Some(declared) = declared else {
        provider.source = Some(ProviderInfoSource::Codeagent);
        provider.read_only = Some(true);
        return provider;
    };
    provider.source = Some(if declared.project {
        ProviderInfoSource::Config
    } else if declared.credential_key == Some("apiKeyEnv") {
        ProviderInfoSource::Env
    } else {
        ProviderInfoSource::Custom
    });
    provider.read_only = Some(declared.read_only);
    if declared.credential_key == Some("apiKeyEnv") {
        provider.env.extend(declared.credential_env);
    }
    provider.key = declared.credential_key.map(str::to_owned);
    if let Some(url) = declared.base_url {
        provider
            .options
            .insert("baseURL".into(), Value::String(url));
    }
    provider
        .options
        .insert("protocol".into(), Value::String(declared.protocol));
    for (key, value) in [
        ("temperature", declared.temperature),
        ("topP", declared.top_p),
    ] {
        if let Some(value) = value.and_then(serde_json::Number::from_f64) {
            provider.options.insert(key.into(), Value::Number(value));
        }
    }
    provider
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

pub(crate) async fn get_session_model(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    session_model(state, session_id, headers, SessionModelRequest::Read).await
}

pub(crate) async fn select_model(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(request): WriteJson<SelectSessionModelRequest>,
) -> Response {
    let command = match request.selection {
        SessionModelSelection::Fixed { model } => SessionModelRequest::Set(model_ref(model)),
        SessionModelSelection::Default => SessionModelRequest::RestoreDefault,
    };
    session_model(state, session_id, headers, command).await
}

#[derive(Clone)]
enum SessionModelRequest {
    Read,
    Set(ModelRef),
    RestoreDefault,
}

async fn session_model(
    state: ServerState,
    session_id: String,
    headers: HeaderMap,
    request: SessionModelRequest,
) -> Response {
    let token_scope = match request {
        SessionModelRequest::Read => TokenScope::Read,
        _ => TokenScope::Write,
    };
    let Some(identity) = state.identify(&headers, token_scope) else {
        return ModelHttpError::Unauthorized.into_response();
    };
    let transcript_identity = (matches!(identity, RequestIdentity::Launcher)
        || state.is_native_resident_client(&identity, &headers))
    .then(|| identity.clone());
    let primary_state = state.clone();
    let primary_id = session_id.clone();
    let primary_request = request.clone();
    let result = tokio::task::spawn_blocking(move || {
        let scope = identity.admission_scope();
        load_session_model_scope(&primary_state, &primary_id, scope)?;
        let selector = primary_state
            .model_selector()
            .ok_or(ModelHttpError::Unavailable)?;
        match primary_request {
            SessionModelRequest::Read => Ok(selector.current(&primary_id, scope)?.model),
            SessionModelRequest::Set(model) => {
                selector.select_for_session(&primary_id, scope, &model)?;
                Ok(model)
            }
            SessionModelRequest::RestoreDefault => {
                Ok(selector.restore_default(&primary_id, scope)?)
            }
        }
    })
    .await;
    match (result, transcript_identity) {
        (Ok(Err(ModelHttpError::SessionNotFound)), Some(identity)) => {
            model_response(transcript_session_model(&state, &session_id, identity, request).await)
        }
        (Ok(result), _) => model_response(result),
        (Err(_), _) => ModelHttpError::Unavailable.into_response(),
    }
}

fn model_response(result: Result<ModelRef, ModelHttpError>) -> Response {
    match result {
        Ok(model) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(SessionModelSelectionResponse {
                model_selection: model_reference(model),
            }),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

async fn transcript_session_model(
    state: &ServerState,
    session_id: &str,
    identity: RequestIdentity,
    request: SessionModelRequest,
) -> Result<ModelRef, ModelHttpError> {
    let Some(port) = state.transcript_session_models.as_ref() else {
        return Err(ModelHttpError::SessionNotFound);
    };
    // 转录会话由本机 SessionService 核验。入口只接纳 Launcher 或宿主登记的本机常驻设备。
    let session_id = SessionId::from(session_id);
    let state = state.clone();
    let port = port.clone();
    port.call_async(|store, _| async move {
        let session = store
            .session(&session_id)
            .await
            .map_err(transcript_session_error)?;
        let routes = identity
            .session_owner()
            .map(|owner| ModelRouteScope::new(owner, None));
        let initial_model = async |use_catalog_fallback: bool| {
            let state = state.clone();
            let identity = identity.clone();
            let routes = routes.clone();
            tokio::task::spawn_blocking(move || {
                let selector = state.model_selector().ok_or(ModelHttpError::Unavailable)?;
                let scope = identity.admission_scope();
                if use_catalog_fallback {
                    let catalog = state.model_catalog().ok_or(ModelHttpError::Unavailable)?;
                    Ok(codeagent_plugin_cac_llm::initial_transcript_model(
                        catalog,
                        selector,
                        scope,
                        routes.as_ref(),
                    )?)
                } else if let Some(routes) = routes.as_ref() {
                    Ok(selector.initial_model_for(scope, routes)?)
                } else {
                    Ok(selector.initial_model(scope)?)
                }
            })
            .await
            .map_err(|_| ModelHttpError::Unavailable)?
        };
        let model = match request {
            SessionModelRequest::Read => {
                return match session.get().await.map_err(transcript_session_error)? {
                    Some(model) => Ok(model),
                    None => initial_model(true).await,
                };
            }
            SessionModelRequest::Set(model) => {
                let catalog = state.model_catalog().ok_or(ModelHttpError::Unavailable)?;
                if !routes.as_ref().map_or_else(
                    || catalog.is_available(&model),
                    |scope| catalog.is_available_for(scope, &model),
                ) {
                    return Err(ModelHttpError::UnknownModel);
                }
                model
            }
            SessionModelRequest::RestoreDefault => initial_model(false).await?,
        };
        let model_name = match state.model_provider_management.as_ref() {
            Some(management) => management
                .model_display_name(&model)
                .map_err(|_| ModelHttpError::Unavailable)?,
            None => None,
        };
        session
            .set(&model, model_name)
            .await
            .map_err(transcript_session_error)?;
        Ok(model)
    })
    .await
    .map_err(|_| ModelHttpError::Unavailable)?
}

fn transcript_session_error(error: TranscriptModelError) -> ModelHttpError {
    match error {
        TranscriptModelError::SessionNotFound => ModelHttpError::SessionNotFound,
        TranscriptModelError::Unavailable => ModelHttpError::Unavailable,
    }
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
    InvalidModelReference,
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

impl From<ModelScopeError> for ModelHttpError {
    fn from(error: ModelScopeError) -> Self {
        match error {
            ModelScopeError::InvalidSelector => Self::InvalidSelector,
            ModelScopeError::WorkspaceNotFound => Self::WorkspaceNotFound,
            ModelScopeError::Unavailable => Self::Unavailable,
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
            Self::InvalidModelReference => (
                Status::BAD_REQUEST,
                "validation",
                "model must be a provider/model reference",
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
