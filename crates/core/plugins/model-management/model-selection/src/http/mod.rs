//! HTTP boundary for the model catalog and the personal default model.
//!
//! The host access middleware authenticates every request and inserts
//! [`RequestPrincipal`] plus, for native desktop connections,
//! [`NativeResidentClient`]. Host-only inputs (the catalog publication read,
//! workspace scope resolution and the refresh event) arrive through callbacks.

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Json, Method};
use axum::{
    body::Bytes,
    extract::{Extension, Query, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::Context;
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
use core_wire::{
    DefaultModelPreferenceResponse, ErrorResponse, ModelReference, SetDefaultModelRequest,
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
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, future::Future, io, pin::Pin, sync::Arc};

use agent_runtime_contracts::TurnAdmissionScope;

const CATALOG_V1: &str = "/api/v1/config/providers";
const CATALOG_V2: &str = "/api/v2/config/providers";
const MODELS: &str = "/api/v1/models";
const DEFAULT_MODEL: &str = "/api/v1/preferences/default-model";

const CATALOG_UNAVAILABLE: &str = "model catalog is unavailable";
const SELECTION_UNAVAILABLE: &str = "model selection is unavailable";
const BODY_LIMIT: usize = 4096;

/// Both versions of config.providers share catalog and desktop authorization rules.
pub fn is_config_providers_path(path: &str) -> bool {
    matches!(path, CATALOG_V1 | CATALOG_V2)
}

/// Routes served by this plugin even while it is not mounted.
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: CATALOG_V1,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: CATALOG_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::GET,
        path: CATALOG_V2,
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
    /// Host verified a desktop catalog read for the resolved user or project scope.
    /// This never authorizes provider management or writes.
    pub desktop_read: bool,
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
/// The final argument is true for either version of config.providers and false for /models.
pub type CatalogScopeResolver =
    Arc<dyn Fn(CatalogCaller<'_>, &ModelCatalogQuery, bool) -> CatalogScopeFuture + Send + Sync>;

pub use model_selection_contracts::{
    CatalogProviderRead, CatalogRead, DeclaredProviderRead, DeclaredUnavailable,
};

pub type CatalogReadFuture = Pin<Box<dyn Future<Output = io::Result<CatalogRead>> + Send>>;
/// Reads the catalog publication for an authorized scope.
pub type CatalogReader = Arc<dyn Fn(Option<ModelRouteScope>) -> CatalogReadFuture + Send + Sync>;

/// Resolves the model scope of a transcript-backed session.
pub type TranscriptScopeResolver = Arc<
    dyn Fn(&SessionId, Option<&str>) -> Result<Option<ModelRouteScope>, ModelSelectionError>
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
    pub(crate) selector: Arc<ModelSelector>,
    pub(crate) catalog: Arc<dyn ModelSelectionCatalog>,
    pub(crate) context: Context,
    pub(crate) catalog_reader: Option<CatalogReader>,
    pub(crate) scope_resolver: Option<CatalogScopeResolver>,
    pub(crate) refresh: crate::refresh::Coordinator,
    pub(crate) providers_read: Option<ProvidersReadCheck>,
    pub(crate) default_model_updater: Option<DefaultModelUpdater>,
}

/// Registers every route owned by this plugin for the current activation.
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    registrar: &HttpRegistrar,
    state: Arc<HttpState>,
) -> io::Result<()> {
    for path in [CATALOG_V1, CATALOG_V2, MODELS] {
        let catalog = state.clone();
        let config_providers = is_config_providers_path(path);
        registrar.register(
            ctx,
            Method::GET,
            path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  native: Option<Extension<NativeResidentClient>>,
                  headers: HeaderMap,
                  query: Result<Query<ModelCatalogQuery>, QueryRejection>| {
                catalog_response(
                    catalog.clone(),
                    principal.map(|Extension(principal)| principal),
                    native.is_some(),
                    headers,
                    query,
                    config_providers,
                )
            },
        )?;
    }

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
                let Some(request) = parse_body::<SetDefaultModelRequest>(&headers, &body) else {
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
    config_providers: bool,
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
                config_providers,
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
            desktop_read: false,
        },
    };
    if !providers_read && !authorization.desktop_read {
        return missing_catalog_scope();
    }

    let force = config_providers && query.refresh;
    let scope = authorization.scope.clone();
    state.refresh.observe(scope.clone(), force).await;
    let contributors = config_providers
        .then(|| state.context.get::<CatalogContributorService>().ok())
        .flatten();

    let pending = if force {
        match state.refresh.begin(scope.clone()) {
            Ok(pending) => pending,
            Err(_) => return unavailable(),
        }
    } else {
        None
    };
    let batch = if let Some(sources) = contributors.clone()
        && (!force || pending.is_some())
    {
        match state
            .refresh
            .contributors(sources, scope.clone(), force)
            .await
        {
            Ok(batch) => batch,
            Err(_) if !force => Default::default(),
            Err(_) => return unavailable(),
        }
    } else {
        Default::default()
    };
    let Some(reader) = state.catalog_reader.clone() else {
        return unavailable();
    };
    let read = match reader(scope.clone()).await {
        Ok(read) => read,
        Err(_) => return unavailable(),
    };
    let selector = state.selector.clone();
    let owner = owner.map(str::to_owned);
    let result = tokio::task::spawn_blocking(move || {
        let mut response = project_catalog(
            read,
            contributors,
            authorization.scope.as_ref(),
            config_providers,
        );
        let digest = config_providers.then(|| catalog_digest(&response));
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
        Ok::<_, ModelError>((response, digest))
    })
    .await;
    match result {
        Ok(Ok((response, digest))) => {
            if let Some(digest) = digest {
                state.refresh.record(scope.clone(), digest).await;
            }
            if let Some(pending) = pending
                && state.refresh.submit(pending, batch).await.is_err()
            {
                return unavailable();
            }
            ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
        }
        Ok(Err(error)) => error.into_response(),
        Err(_) => unavailable(),
    }
}

// Compare exactly the visible provider fields, including flattened metadata.
// Launcher-specific fallback choices are added only after the comparison.
pub(crate) fn project_catalog(
    read: CatalogRead,
    contributors: Option<cordis_plugin_sdk::ServiceRef<CatalogContributorService>>,
    scope: Option<&ModelRouteScope>,
    config_providers: bool,
) -> ProviderConfigProvidersResult {
    let mut response = ProviderConfigProvidersResult {
        providers: read.providers.into_iter().map(catalog_provider).collect(),
        default: read.defaults,
        source_fields: BTreeMap::new(),
    };
    if config_providers {
        project_configuration(&mut response.providers, read.declared);
    }
    if let Some(contributors) = contributors {
        let _ = contributors.call(|service, _| {
            for contributor in &service.0 {
                merge_catalog_contribution(&mut response, contributor.contribute(scope));
            }
        });
    }
    response
}

pub(crate) fn catalog_digest(response: &ProviderConfigProvidersResult) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    // Serialize through the wire DTO so filtered and reserved keys are ignored.
    serde_json::to_value(response)
        .expect("provider responses contain JSON values")
        .hash(&mut hasher);
    hasher.finish()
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

pub(super) fn merge_catalog_contribution(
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

fn parse_body<T: DeserializeOwned>(headers: &HeaderMap, body: &Bytes) -> Option<T> {
    if body.len() > BODY_LIMIT || !is_json(headers) {
        return None;
    }
    serde_json::from_slice(body).ok()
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
