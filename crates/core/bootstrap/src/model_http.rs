//! HTTP projection of the deployment model catalog and session selection.

use crate::{
    ErrorResponse, RequestIdentity, ServerState,
    device_credentials::TokenScope,
    model_scope::{
        CatalogScopeResolution, ModelScopeError, authorize_desktop_catalog_scope,
        authorize_model_catalog_scope, launcher_catalog_scope, load_session_model_scope,
    },
    write_json::WriteJson,
};
use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_cac_llm::{CatalogProvider, CatalogProviderSource};
use context_management_contracts::session::{SessionError, service::SessionService};
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_wire::{
    DefaultModelPreferenceResponse, ModelReference, SelectSessionModelRequest,
    SessionModelSelection, SessionModelSelectionResponse, SetDefaultModelRequest,
    responses::config::{
        ProviderConfigProvidersResult, ProviderInfo, ProviderInfoModelsValue, ProviderInfoSource,
    },
};
use model_access_contracts::services::{CatalogContribution, LlmRuntime};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};
use model_selection_contracts::SessionModelRequest;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path as FsPath, PathBuf},
};

#[cfg(test)]
#[path = "../tests/unit/model_http/tests.rs"]
mod tests;

pub(crate) const CATALOG_PATH: &str = "/api/v2/config/providers";
pub(crate) const MODELS_PATH: &str = "/api/v1/models";
pub(crate) const SELECTION_PATH: &str = "/api/v1/sessions/{session_id}/model";
pub(crate) const DEFAULT_MODEL_PATH: &str = "/api/v1/preferences/default-model";

/// Query parameters accepted by the host's V2 model catalog route.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalogQuery {
    directory: Option<String>,
    workspace: Option<String>,
    #[serde(default)]
    refresh: bool,
}

pub(crate) async fn get_catalog(
    State(state): State<ServerState>,
    headers: HeaderMap,
    query: Result<Query<ModelCatalogQuery>, QueryRejection>,
) -> Response {
    catalog_response(state, headers, query, false).await
}

pub(crate) async fn get_v2_catalog(
    State(state): State<ServerState>,
    headers: HeaderMap,
    query: Result<Query<ModelCatalogQuery>, QueryRejection>,
) -> Response {
    catalog_response(state, headers, query, true).await
}

/// A catalog query resolved under the caller's model-read authorization.
#[derive(Debug)]
pub struct AuthorizedModelCatalogQuery {
    scope: Option<ModelRouteScope>,
    refresh: bool,
}

impl AuthorizedModelCatalogQuery {
    /// The authorized directory or workspace scope. The launcher can have an unscoped catalog.
    pub fn scope(&self) -> Option<&ModelRouteScope> {
        self.scope.as_ref()
    }

    /// Whether the caller requested a forced refresh.
    pub fn refresh(&self) -> bool {
        self.refresh
    }
}

impl ServerState {
    /// Applies the V2 catalog route's authentication and selector rules to a host handler.
    ///
    /// Returns the same HTTP error response as the catalog route on rejection.
    pub async fn authorize_model_catalog_query(
        &self,
        headers: HeaderMap,
        query: Result<Query<ModelCatalogQuery>, QueryRejection>,
    ) -> Result<AuthorizedModelCatalogQuery, Response> {
        authorize_catalog_query(self, headers, query, true)
            .await
            .map(|(query, _)| query)
            .map_err(IntoResponse::into_response)
    }
}

async fn authorize_catalog_query(
    state: &ServerState,
    headers: HeaderMap,
    query: Result<Query<ModelCatalogQuery>, QueryRejection>,
    is_v2: bool,
) -> Result<(AuthorizedModelCatalogQuery, Option<RequestIdentity>), ModelHttpError> {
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
            return Ok((
                CatalogScopeResolution::Resolved(scope),
                Some(identity),
                is_v2 && query.refresh,
            ));
        }
        let identity = catalog_identity?;
        let scope = if is_v2
            && authorization_state.auth_token.is_some()
            && matches!(identity, RequestIdentity::Launcher)
            && query.workspace.is_none()
            && let Some(directory) = query.directory.as_deref()
        {
            launcher_catalog_scope(&authorization_state, directory)
        } else {
            authorize_model_catalog_scope(
                &authorization_state,
                identity.session_owner(),
                query.workspace.as_deref(),
                query.directory.as_deref(),
            )
            .map(CatalogScopeResolution::Resolved)
        }?;
        Ok((scope, None, is_v2 && query.refresh))
    })
    .await;
    let (scope, desktop, force) = match authorized {
        Ok(Ok(projection)) => projection,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(ModelHttpError::Unavailable),
    };
    let scope = match scope.resolve(state).await {
        Ok(scope) => scope,
        Err(error) => return Err(error.into()),
    };
    Ok((
        AuthorizedModelCatalogQuery {
            scope,
            refresh: force,
        },
        desktop,
    ))
}

async fn catalog_response(
    state: ServerState,
    headers: HeaderMap,
    query: Result<Query<ModelCatalogQuery>, QueryRejection>,
    is_v2: bool,
) -> Response {
    let (
        AuthorizedModelCatalogQuery {
            scope,
            refresh: force,
        },
        desktop,
    ) = match authorize_catalog_query(&state, headers, query, is_v2).await {
        Ok(authorized) => authorized,
        Err(error) => return error.into_response(),
    };
    let contributors = is_v2.then(|| state.catalog_contributors()).flatten();
    if let Some(contributors) = contributors.clone() {
        let scope = scope.clone();
        let _ = tokio::task::spawn_blocking(move || {
            contributors.call(|service, _| {
                for contributor in &service.0 {
                    contributor.refresh_if_cold(scope.as_ref(), force);
                }
            })
        })
        .await;
    }
    let (snapshot, declared) = match state.model_catalog_snapshot(scope.clone()).await {
        Ok(snapshot) => snapshot,
        Err(_) => return ModelHttpError::Unavailable.into_response(),
    };
    let refresh_bus = force.then(|| state.sse_event_bus()).flatten();
    let result = tokio::task::spawn_blocking(move || {
        let mut response = ProviderConfigProvidersResult {
            providers: snapshot
                .providers
                .into_iter()
                .map(catalog_provider)
                .collect(),
            default: snapshot.defaults,
            source_fields: BTreeMap::new(),
        };
        if is_v2 {
            codeagent_plugin_model_custom::provider_api::project_configuration(
                &mut response.providers,
                declared,
            );
        }
        // The old TUI interprets this extra map entry as a pointer to the effective model.
        if let Some(identity) = desktop
            && !response.default.contains_key("default")
        {
            let selector = state.model_selector().ok_or(ModelHttpError::Unavailable)?;
            match selector.initial_model_with_fallback(identity.admission_scope(), scope.as_ref()) {
                Ok(model) => {
                    response.default.insert(
                        "default".into(),
                        model.provider_id.clone().unwrap_or_default(),
                    );
                    response
                        .default
                        .insert(model.provider_id.unwrap_or_default(), model.model_id);
                }
                Err(ModelSelectionError::ModelUnavailable) => {}
                Err(error) => return Err(error.into()),
            }
        }
        if let Some(contributors) = contributors {
            let _ = contributors.call(|service, _| {
                for contributor in &service.0 {
                    merge_catalog_contribution(
                        &mut response,
                        contributor.contribute(scope.as_ref()),
                    );
                }
            });
        }
        Ok::<_, ModelHttpError>(response)
    })
    .await;
    match result {
        Ok(Ok(result)) => {
            if let Some(bus) = refresh_bus {
                let _ = bus
                    .append_async(core_contracts::sse_event::EventAppendInput::new(
                        "providers.refreshed",
                        None,
                        serde_json::json!({}),
                    ))
                    .await;
            }
            ([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response()
        }
        Ok(Err(error)) => error.into_response(),
        Err(_) => ModelHttpError::Unavailable.into_response(),
    }
}

fn merge_catalog_contribution(
    response: &mut ProviderConfigProvidersResult,
    contribution: CatalogContribution,
) {
    let Some(provider) = response
        .providers
        .iter_mut()
        .find(|p| p.id == contribution.provider_id)
    else {
        return;
    };
    for (key, value) in contribution.top_level {
        if !matches!(key.as_str(), "providers" | "default") {
            response.source_fields.entry(key).or_insert(value);
        }
    }
    for (id, model) in contribution.models {
        let Some(entry) = provider.models.get_mut(&id) else {
            continue;
        };
        let valid = |value: &f64| value.is_finite() && *value > 0.0;
        if let Some(value) = model.max_context_tokens.filter(valid) {
            entry.max_context_tokens.get_or_insert(value);
        }
        if let Some(value) = model.max_input_tokens.filter(valid) {
            entry.max_input_tokens.get_or_insert(value);
        }
        for (key, value) in model.fields {
            if !matches!(key.as_str(), "max_context_tokens" | "max_input_tokens") {
                entry.additional_properties.entry(key).or_insert(value);
            }
        }
    }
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

fn catalog_provider(provider: CatalogProvider) -> ProviderInfo {
    let source = match provider.source {
        CatalogProviderSource::Codeagent => ProviderInfoSource::Codeagent,
        CatalogProviderSource::Custom => ProviderInfoSource::Custom,
    };
    ProviderInfo {
        id: provider.id,
        name: provider.name,
        source: Some(source),
        env: Vec::new(),
        key: None,
        options: BTreeMap::new(),
        models: provider
            .model_ids
            .into_iter()
            .map(|id| {
                let additional_properties =
                    provider
                        .unavailable_reason
                        .map_or_else(BTreeMap::new, |reason| {
                            BTreeMap::from([
                                ("disabled".to_owned(), true.into()),
                                ("disabled_reason".to_owned(), reason.into()),
                            ])
                        });
                (
                    id,
                    ProviderInfoModelsValue {
                        max_context_tokens: None,
                        max_input_tokens: None,
                        additional_properties,
                    },
                )
            })
            .collect(),
        status: None,
        read_only: None,
    }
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
    let Some(selector) = state.lifecycle_context().and_then(|context| {
        context
            .get::<model_selection_contracts::TranscriptModelSelector>()
            .ok()
    }) else {
        return Err(ModelHttpError::SessionNotFound);
    };
    // 转录会话由本机 SessionService 核验。入口只接纳 Launcher 或宿主登记的本机常驻设备。
    let session_id = SessionId::from(session_id);
    let state = state.clone();
    let lookup = session_id.clone();
    let routes = tokio::task::spawn_blocking(move || {
        let owner = identity.session_owner();
        if state.model_settings_loader.is_none() {
            return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
        }
        let sessions = state
            .lifecycle_context()
            .ok_or(ModelHttpError::Unavailable)?
            .get::<SessionService>()
            .map_err(|_| ModelHttpError::Unavailable)?;
        let location = sessions
            .call(|service, _| {
                let workspace = service.api.get_workspace_id(&lookup)?;
                let root = workspace
                    .is_none()
                    .then(|| service.api.get_create_cwd(&lookup))
                    .transpose()?;
                Ok::<_, SessionError>((workspace, root))
            })
            .map_err(|_| ModelHttpError::Unavailable)?;
        let (workspace, root) = match location {
            Ok(location) => location,
            // Offline transcript sessions are still readable after restart.
            Err(SessionError::NotFound) => {
                return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
            }
            Err(_) => return Err(ModelHttpError::Unavailable),
        };
        crate::model_scope::transcript_routes(
            &state,
            owner,
            workspace.as_ref().map(|id| id.as_str()),
            root.as_deref().and_then(FsPath::to_str),
        )
        .map_err(ModelHttpError::from)
    })
    .await
    .map_err(|_| ModelHttpError::Unavailable)??;
    selector
        .call_async(move |service, _| async move {
            service.0.select(&session_id, routes, request).await
        })
        .await
        .map_err(|_| ModelHttpError::Unavailable)?
        .map_err(ModelHttpError::from)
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
        let requested = request.model.map(model_ref);
        let scope = identity.admission_scope();
        let model = match state.lifecycle_context().and_then(|context| {
            context
                .get::<codeagent_plugin_configuration_and_feature_flags::UserGlobalSettings>()
                .ok()
        }) {
            Some(settings) => settings
                .call(|settings, _| {
                    settings.update_default_model(selector, scope, requested.as_ref())
                })
                .map_err(|_| ModelHttpError::Unavailable)??,
            None => selector.update_default(scope, requested.as_ref())?,
        };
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
        // 传输层的空串表示省略接入标识。
        provider_id: (!model.provider_id.is_empty()).then_some(model.provider_id),
        model_id: model.model_id,
    }
}

fn model_reference(model: ModelRef) -> ModelReference {
    ModelReference {
        provider_id: model.provider_id.unwrap_or_default(),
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
