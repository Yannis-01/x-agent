//! HTTP boundary for the deployment model catalog, session selection and the
//! personal default model.
//!
//! The host access middleware authenticates every request and inserts
//! [`RequestPrincipal`] plus, for native desktop connections,
//! [`NativeResidentClient`]. Host-only inputs (the catalog publication read,
//! workspace scope resolution and the refresh event) arrive through callbacks.

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Json, Method};
use axum::{
    body::Bytes,
    extract::{Extension, Path, Query, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::Context;
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
use core_wire::{
    DefaultModelPreferenceResponse, ErrorResponse, ModelReference, SelectSessionModelRequest,
    SessionModelSelection, SessionModelSelectionResponse, SetDefaultModelRequest,
    responses::config::{
        ProviderConfigProvidersResult, ProviderInfo, ProviderInfoModelsValue, ProviderInfoSource,
        ProviderInfoStatus,
    },
};
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError,
    services::CatalogContribution, services::CatalogContributorService,
};
use model_selection_contracts::services::ModelSelector;
use model_selection_contracts::{SessionModelRequest, TranscriptModelSelector};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, future::Future, io, pin::Pin, sync::Arc};

use agent_runtime_contracts::TurnAdmissionScope;

const CATALOG: &str = "/api/v2/config/providers";
const MODELS: &str = "/api/v1/models";
const SESSION_MODEL: &str = "/api/v1/sessions/{session_id}/model";
const DEFAULT_MODEL: &str = "/api/v1/preferences/default-model";

const CATALOG_UNAVAILABLE: &str = "model catalog is unavailable";
const SELECTION_UNAVAILABLE: &str = "model selection is unavailable";
const BODY_LIMIT: usize = 4096;

/// Routes served by this plugin even while it is not mounted.
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: CATALOG,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: CATALOG_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::GET,
        path: MODELS,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: CATALOG_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::GET,
        path: SESSION_MODEL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: SELECTION_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PUT,
        path: SESSION_MODEL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: SELECTION_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::GET,
        path: DEFAULT_MODEL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: SELECTION_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PUT,
        path: DEFAULT_MODEL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: SELECTION_UNAVAILABLE,
    },
];

/// Query parameters accepted by the host's model catalog routes.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalogQuery {
    pub directory: Option<String>,
    pub workspace: Option<String>,
    #[serde(default)]
    pub refresh: bool,
}

/// The authenticated caller of a catalog route.
#[derive(Clone, Copy, Debug)]
pub struct CatalogCaller<'a> {
    pub owner: Option<&'a str>,
    pub launcher: bool,
    pub native_resident: bool,
}

/// The host's catalog-scope decision for one request.
#[derive(Debug)]
pub struct CatalogAuthorization {
    pub scope: Option<ModelRouteScope>,
    /// Whether the desktop "default" pointer may be projected.
    pub desktop_default: bool,
    /// Whether the request was authorized through the desktop install directory.
    pub desktop_bin: bool,
}

/// Failure to resolve a catalog scope.
#[derive(Debug)]
pub enum CatalogScopeError {
    MissingCatalogScope,
    InvalidSelector,
    WorkspaceNotFound,
    Unavailable,
}

pub type CatalogScopeFuture =
    Pin<Box<dyn Future<Output = Result<CatalogAuthorization, CatalogScopeError>> + Send>>;
/// Resolves the authorized model scope for a catalog request.
pub type CatalogScopeResolver =
    Arc<dyn Fn(CatalogCaller<'_>, &ModelCatalogQuery, bool) -> CatalogScopeFuture + Send + Sync>;

/// A catalog entry as published by the host's provider management.
#[derive(Debug)]
pub struct CatalogProviderRead {
    pub id: String,
    pub name: String,
    pub custom: bool,
    pub model_ids: Vec<String>,
    pub unavailable_reason: Option<&'static str>,
}

/// The disabled-provider classification kept by the host's provider management.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredUnavailable {
    Disabled,
    MissingCredential,
    MissingModel,
    Other,
}

/// A declared-but-unavailable provider row.
#[derive(Debug)]
pub struct DeclaredProviderRead {
    pub name: String,
    pub model_ids: Vec<String>,
    pub model_names: BTreeMap<String, String>,
    pub base_url: Option<String>,
    pub credential_configured: bool,
    pub read_only: bool,
    pub unavailable: DeclaredUnavailable,
}

/// A consistent catalog publication read.
#[derive(Debug)]
pub struct CatalogRead {
    pub providers: Vec<CatalogProviderRead>,
    pub defaults: BTreeMap<String, String>,
    pub declared: BTreeMap<String, DeclaredProviderRead>,
}

pub type CatalogReadFuture = Pin<Box<dyn Future<Output = io::Result<CatalogRead>> + Send>>;
/// Reads the catalog publication for an authorized scope.
pub type CatalogReader = Arc<dyn Fn(Option<ModelRouteScope>) -> CatalogReadFuture + Send + Sync>;

/// Resolves the model scope of a transcript-backed session.
pub type TranscriptScopeResolver = Arc<
    dyn Fn(&SessionId, Option<&str>) -> Result<Option<ModelRouteScope>, ModelSelectionError>
        + Send
        + Sync,
>;

/// Resolves and loads the model scope of a session before selection.
pub type SessionScopeResolver = Arc<
    dyn Fn(&str, TurnAdmissionScope<'_>) -> Result<Option<ModelRouteScope>, ModelSelectionError>
        + Send
        + Sync,
>;

pub type RefreshFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
/// Publishes the `providers.refreshed` event after a forced catalog refresh.
pub type RefreshPublisher = Arc<dyn Fn() -> RefreshFuture + Send + Sync>;

/// Reports whether the request's token also grants `providers:read`.
pub type ProvidersReadCheck = Arc<dyn Fn(&HeaderMap) -> bool + Send + Sync>;

/// Coordinates HTTP preference writes with the host's global configuration stream.
pub type DefaultModelUpdater = Arc<
    dyn Fn(
            &ModelSelector,
            TurnAdmissionScope<'_>,
            Option<&ModelRef>,
        ) -> Result<Option<ModelRef>, ModelSelectionError>
        + Send
        + Sync,
>;

/// Host-owned state and callbacks needed by the HTTP boundary.
pub(crate) struct HttpState {
    pub(crate) transcript_scope: Option<TranscriptScopeResolver>,
    pub(crate) selector: Arc<ModelSelector>,
    pub(crate) transcript: Option<Arc<TranscriptModelSelector>>,
    pub(crate) store: Arc<dyn model_access_contracts::ModelSelectionStore>,
    pub(crate) catalog: Arc<dyn ModelSelectionCatalog>,
    pub(crate) context: Context,
    pub(crate) session_scope: Option<SessionScopeResolver>,
    pub(crate) catalog_reader: Option<CatalogReader>,
    pub(crate) scope_resolver: Option<CatalogScopeResolver>,
    pub(crate) refresh: Option<RefreshPublisher>,
    pub(crate) providers_read: Option<ProvidersReadCheck>,
    pub(crate) default_model_updater: Option<DefaultModelUpdater>,
}

/// Registers every route owned by this plugin for the current activation.
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    registrar: &HttpRegistrar,
    state: Arc<HttpState>,
) -> io::Result<()> {
    let catalog = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        CATALOG,
        move |principal: Option<Extension<RequestPrincipal>>,
              native: Option<Extension<NativeResidentClient>>,
              headers: HeaderMap,
              query: Result<Query<ModelCatalogQuery>, QueryRejection>| {
            let state = catalog.clone();
            async move {
                catalog_response(
                    state,
                    principal.map(|Extension(principal)| principal),
                    native.is_some(),
                    headers,
                    query,
                    true,
                )
                .await
            }
        },
    )?;

    let models = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        MODELS,
        move |principal: Option<Extension<RequestPrincipal>>,
              native: Option<Extension<NativeResidentClient>>,
              headers: HeaderMap,
              query: Result<Query<ModelCatalogQuery>, QueryRejection>| {
            let state = models.clone();
            async move {
                catalog_response(
                    state,
                    principal.map(|Extension(principal)| principal),
                    native.is_some(),
                    headers,
                    query,
                    false,
                )
                .await
            }
        },
    )?;

    let reading = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        SESSION_MODEL,
        move |principal: Option<Extension<RequestPrincipal>>,
              native: Option<Extension<NativeResidentClient>>,
              Path(session_id): Path<String>| {
            let state = reading.clone();
            async move {
                session_model(
                    state,
                    session_id,
                    principal.map(|Extension(principal)| principal),
                    native.is_some(),
                    SessionModelRequest::Read,
                )
                .await
            }
        },
    )?;

    let selecting = state.clone();
    registrar.register(
        ctx,
        Method::PUT,
        SESSION_MODEL,
        move |principal: Option<Extension<RequestPrincipal>>,
              native: Option<Extension<NativeResidentClient>>,
              Path(session_id): Path<String>,
              headers: HeaderMap,
              body: Bytes| {
            let state = selecting.clone();
            async move {
                let Ok(request) = parse_body::<SelectSessionModelRequest>(&headers, &body) else {
                    return invalid_body();
                };
                let command = match request.selection {
                    SessionModelSelection::Fixed { model } => {
                        SessionModelRequest::Set(model_ref(model))
                    }
                    SessionModelSelection::Default => SessionModelRequest::RestoreDefault,
                };
                session_model(
                    state,
                    session_id,
                    principal.map(|Extension(principal)| principal),
                    native.is_some(),
                    command,
                )
                .await
            }
        },
    )?;

    let defaulting = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        DEFAULT_MODEL,
        move |principal: Option<Extension<RequestPrincipal>>| {
            let state = defaulting.clone();
            async move {
                get_default_model(state, principal.map(|Extension(principal)| principal)).await
            }
        },
    )?;

    let setting = state;
    registrar.register(
        ctx,
        Method::PUT,
        DEFAULT_MODEL,
        move |principal: Option<Extension<RequestPrincipal>>, headers: HeaderMap, body: Bytes| {
            let state = setting.clone();
            async move {
                let Ok(request) = parse_body::<SetDefaultModelRequest>(&headers, &body) else {
                    return invalid_body();
                };
                set_default_model(
                    state,
                    principal.map(|Extension(principal)| principal),
                    &headers,
                    request,
                )
                .await
            }
        },
    )
}

fn principal_parts(principal: &RequestPrincipal) -> (Option<&str>, bool, TurnAdmissionScope<'_>) {
    match principal {
        RequestPrincipal::Launcher => (None, true, TurnAdmissionScope::Launcher),
        RequestPrincipal::Device { owner_id } => (
            Some(owner_id.as_str()),
            false,
            TurnAdmissionScope::Owner(owner_id),
        ),
    }
}

async fn catalog_response(
    state: Arc<HttpState>,
    principal: Option<RequestPrincipal>,
    native_resident: bool,
    headers: HeaderMap,
    query: Result<Query<ModelCatalogQuery>, QueryRejection>,
    is_v2: bool,
) -> Response {
    let Some(principal) = principal else {
        return unauthorized();
    };
    let (owner, launcher, _) = principal_parts(&principal);
    let providers_read = state
        .providers_read
        .as_ref()
        .is_none_or(|check| check(&headers));
    let query = match query {
        Ok(Query(query)) => query,
        Err(_) => {
            return if providers_read {
                invalid_selector()
            } else {
                missing_catalog_scope()
            };
        }
    };
    let authorization = match &state.scope_resolver {
        Some(resolver) => {
            match resolver(
                CatalogCaller {
                    owner,
                    launcher,
                    native_resident,
                },
                &query,
                is_v2,
            )
            .await
            {
                Ok(authorization) => authorization,
                Err(error) => return scope_error(error),
            }
        }
        None => CatalogAuthorization {
            scope: owner.map(|owner| ModelRouteScope::new(owner, None)),
            desktop_default: false,
            desktop_bin: false,
        },
    };
    if !providers_read && !authorization.desktop_bin {
        return missing_catalog_scope();
    }

    let force = is_v2 && query.refresh;
    let scope = authorization.scope.clone();
    let contributors = is_v2
        .then(|| state.context.get::<CatalogContributorService>().ok())
        .flatten();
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
    let Some(reader) = state.catalog_reader.clone() else {
        return unavailable();
    };
    let read = match reader(scope).await {
        Ok(read) => read,
        Err(_) => return unavailable(),
    };
    let selector = state.selector.clone();
    let owner = owner.map(str::to_owned);
    let result = tokio::task::spawn_blocking(move || {
        let mut response = ProviderConfigProvidersResult {
            providers: read.providers.into_iter().map(catalog_provider).collect(),
            default: read.defaults,
            source_fields: BTreeMap::new(),
        };
        if is_v2 {
            project_configuration(&mut response.providers, read.declared);
        }
        if authorization.desktop_default && !response.default.contains_key("default") {
            let scope = owner
                .as_deref()
                .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner);
            match selector.initial_model_with_fallback(scope, authorization.scope.as_ref()) {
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
                Err(error) => return Err(ModelError::from(error)),
            }
        }
        if let Some(contributors) = contributors {
            let _ = contributors.call(|service, _| {
                for contributor in &service.0 {
                    merge_catalog_contribution(
                        &mut response,
                        contributor.contribute(authorization.scope.as_ref()),
                    );
                }
            });
        }
        Ok::<_, ModelError>(response)
    })
    .await;
    match result {
        Ok(Ok(response)) => {
            if force && let Some(publish) = state.refresh.clone() {
                publish().await;
            }
            ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
        }
        Ok(Err(error)) => error.into_response(),
        Err(_) => unavailable(),
    }
}

fn catalog_provider(provider: CatalogProviderRead) -> ProviderInfo {
    let source = if provider.custom {
        ProviderInfoSource::Custom
    } else {
        ProviderInfoSource::Codeagent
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
                                ("disabled".to_owned(), Value::Bool(true)),
                                (
                                    "disabled_reason".to_owned(),
                                    Value::String(reason.to_owned()),
                                ),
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

fn project_configuration(
    providers: &mut Vec<ProviderInfo>,
    declared: BTreeMap<String, DeclaredProviderRead>,
) {
    for (id, entry) in declared {
        let provider = match providers.iter().position(|provider| provider.id == id) {
            Some(index) if providers[index].source == Some(ProviderInfoSource::Custom) => {
                &mut providers[index]
            }
            Some(_) => continue,
            None => {
                providers.push(ProviderInfo {
                    id,
                    name: entry.name.clone(),
                    source: Some(ProviderInfoSource::Custom),
                    env: Vec::new(),
                    key: None,
                    options: BTreeMap::new(),
                    models: BTreeMap::new(),
                    status: None,
                    read_only: None,
                });
                providers.last_mut().expect("just added provider")
            }
        };
        provider.name = entry.name;
        provider.read_only = Some(entry.read_only);
        provider.status = Some(
            if provider
                .models
                .values()
                .any(|model| !model.additional_properties.contains_key("disabled"))
            {
                ProviderInfoStatus::Available
            } else {
                match entry.unavailable {
                    DeclaredUnavailable::Disabled => ProviderInfoStatus::Disabled,
                    DeclaredUnavailable::MissingCredential => ProviderInfoStatus::MissingAuth,
                    DeclaredUnavailable::MissingModel if !entry.credential_configured => {
                        ProviderInfoStatus::MissingAuth
                    }
                    _ => ProviderInfoStatus::Error,
                }
            },
        );
        if let Some(url) = entry.base_url {
            provider
                .options
                .insert("baseURL".into(), Value::String(url));
        }
        for (id, name) in entry.model_names {
            if let Some(row) = provider.models.get_mut(&id) {
                row.additional_properties
                    .insert("name".into(), Value::String(name));
            }
        }
    }
}

fn merge_catalog_contribution(
    response: &mut ProviderConfigProvidersResult,
    contribution: CatalogContribution,
) {
    let Some(provider) = response
        .providers
        .iter_mut()
        .find(|provider| provider.id == contribution.provider_id)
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

async fn session_model(
    state: Arc<HttpState>,
    session_id: String,
    principal: Option<RequestPrincipal>,
    native_resident: bool,
    request: SessionModelRequest,
) -> Response {
    let Some(principal) = principal else {
        return unauthorized();
    };
    let (owner, launcher, _) = principal_parts(&principal);
    let owner = owner.map(str::to_owned);
    if launcher || native_resident {
        let transcript_owner = owner.clone();
        let routes = if let Some(resolve) = state.transcript_scope.clone() {
            let id = SessionId::from(session_id.as_str());
            match tokio::task::spawn_blocking(move || resolve(&id, transcript_owner.as_deref()))
                .await
            {
                Ok(Ok(routes)) => routes,
                Ok(Err(error)) => return model_response(Err(error.into())),
                Err(_) => return model_response(Err(ModelError::Unavailable)),
            }
        } else {
            transcript_owner.map(|owner| ModelRouteScope::new(owner, None))
        };
        match transcript_session_model(&state, &session_id, routes, request.clone()).await {
            Err(ModelError::SessionNotFound) => {}
            result => return model_response(result),
        }
    }
    let result = tokio::task::spawn_blocking(move || {
        let scope = owner
            .as_deref()
            .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner);
        if let Some(resolve) = &state.session_scope {
            resolve(&session_id, scope)?;
        } else {
            state.store.session_scope(&session_id, scope)?;
        }
        match request {
            SessionModelRequest::Read => Ok(state.selector.current(&session_id, scope)?.model),
            SessionModelRequest::Set(model) => {
                state
                    .selector
                    .select_for_session(&session_id, scope, &model)?;
                Ok(model)
            }
            SessionModelRequest::RestoreDefault => {
                Ok(state.selector.restore_default(&session_id, scope)?)
            }
        }
    })
    .await;
    match result {
        Ok(result) => model_response(result),
        Err(_) => unavailable(),
    }
}

async fn transcript_session_model(
    state: &HttpState,
    session_id: &str,
    routes: Option<ModelRouteScope>,
    request: SessionModelRequest,
) -> Result<ModelRef, ModelError> {
    let Some(transcript) = &state.transcript else {
        return Err(ModelError::SessionNotFound);
    };
    let session_id = SessionId::from(session_id);
    transcript
        .0
        .select(&session_id, routes, request)
        .await
        .map_err(ModelError::from)
}

fn model_response(result: Result<ModelRef, ModelError>) -> Response {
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

async fn get_default_model(state: Arc<HttpState>, principal: Option<RequestPrincipal>) -> Response {
    let Some(principal) = principal else {
        return unauthorized();
    };
    let (owner, _, _) = principal_parts(&principal);
    let owner = owner.map(str::to_owned);
    let result = tokio::task::spawn_blocking(move || {
        let scope = owner
            .as_deref()
            .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner);
        let model = state.selector.default_preference(scope)?;
        let deployment_default = state.catalog.deployment_default_snapshot();
        Ok(default_model_response(model, deployment_default))
    })
    .await;
    model_result(result)
}

async fn set_default_model(
    state: Arc<HttpState>,
    principal: Option<RequestPrincipal>,
    headers: &HeaderMap,
    request: SetDefaultModelRequest,
) -> Response {
    let Some(principal) = principal else {
        return unauthorized();
    };
    let (owner, _, _) = principal_parts(&principal);
    let owner = owner.map(str::to_owned);
    let providers_read = state
        .providers_read
        .as_ref()
        .is_none_or(|check| check(headers));
    let result = tokio::task::spawn_blocking(move || {
        let scope = owner
            .as_deref()
            .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner);
        let requested = request.model.map(model_ref);
        let model = match &state.default_model_updater {
            Some(update) => update(&state.selector, scope, requested.as_ref())?,
            None => state.selector.update_default(scope, requested.as_ref())?,
        };
        let deployment_default = providers_read
            .then(|| state.catalog.deployment_default_snapshot())
            .flatten();
        Ok(default_model_response(model, deployment_default))
    })
    .await;
    model_result(result)
}

fn default_model_response(
    model: Option<ModelRef>,
    deployment_default: Option<ModelRef>,
) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(DefaultModelPreferenceResponse {
            model: model.map(model_reference),
            deployment_default: deployment_default.map(model_reference),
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

fn model_result(result: Result<Result<Response, ModelError>, tokio::task::JoinError>) -> Response {
    match result {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => error.into_response(),
        Err(_) => unavailable(),
    }
}

fn parse_body<T: DeserializeOwned>(headers: &HeaderMap, body: &Bytes) -> Result<T, Response> {
    if body.len() > BODY_LIMIT {
        return Err(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    }
    if !is_json(headers) {
        return Err(body_error(StatusCode::UNSUPPORTED_MEDIA_TYPE));
    }
    serde_json::from_slice(body).map_err(|_| body_error(StatusCode::BAD_REQUEST))
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let essence = value.split(';').next().unwrap_or("").trim();
            match essence.split_once('/') {
                Some((kind, subtype)) => {
                    kind.eq_ignore_ascii_case("application")
                        && (subtype.eq_ignore_ascii_case("json")
                            || subtype.to_ascii_lowercase().ends_with("+json"))
                }
                None => false,
            }
        })
}

fn unauthorized() -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(
            ErrorResponse::new("permission_denied", "Bearer token required", false)
                .with_status(StatusCode::UNAUTHORIZED),
        ),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
    response
}

fn invalid_body() -> Response {
    body_error(StatusCode::BAD_REQUEST)
}

fn body_error(status: StatusCode) -> Response {
    (
        status,
        Json(
            ErrorResponse::new("validation", "invalid JSON request body", false)
                .with_status(status),
        ),
    )
        .into_response()
}

fn unavailable() -> Response {
    ModelError::Unavailable.into_response()
}

fn invalid_selector() -> Response {
    ModelError::InvalidSelector.into_response()
}

fn missing_catalog_scope() -> Response {
    ModelError::MissingCatalogScope.into_response()
}

fn scope_error(error: CatalogScopeError) -> Response {
    match error {
        CatalogScopeError::MissingCatalogScope => missing_catalog_scope(),
        CatalogScopeError::InvalidSelector => invalid_selector(),
        CatalogScopeError::WorkspaceNotFound => ModelError::WorkspaceNotFound.into_response(),
        CatalogScopeError::Unavailable => unavailable(),
    }
}

#[derive(Debug)]
enum ModelError {
    MissingCatalogScope,
    InvalidSelector,
    WorkspaceNotFound,
    SessionNotFound,
    UnknownModel,
    Conflict,
    RecoveryRequired,
    Unavailable,
}

impl From<ModelSelectionError> for ModelError {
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

impl IntoResponse for ModelError {
    fn into_response(self) -> Response {
        use StatusCode as Status;
        let (status, code, detail) = match self {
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
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
        }
        response
    }
}
