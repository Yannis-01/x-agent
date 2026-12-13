//! Settings-backed management for community model providers.

use crate::{
    ServerState,
    device_credentials::TokenScope,
    model_http::{ModelHttpError, identify_other_scope},
    model_scope::resolve_model_workspace,
    service::{SETTINGS_MODEL_CONNECTIONS, settings_model_credentials},
    write_json::WriteJson,
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Query},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, patch, put},
};
use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
use codeagent_plugin_configuration_and_feature_flags::{
    ModelProviderSettings,
    settings::{ModelProviderWrite, ProjectModelSettings, document::parse_file},
};
use codeagent_plugin_model_custom::{
    LockedProviderSettings, ProbeError, ProbeReply, ProviderManagement as ManagedProviders,
    ProviderManagementError, ProviderManagementPolicy,
    provider_api::{self, ProviderRequest},
    provider_store::{
        ModelRowPatch, ProviderCredential, ProviderMutation, ProviderPatch, ProviderRetry,
        ProviderSummary, StoreError,
    },
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use cordis_rs::ServiceRef;
use core_contracts::{ModelRef, ModelRouteScope};
use model_providers_contracts::{
    requests::provider::ProviderTestRequest, responses::provider::ProviderCrudResponse,
};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, io, path::Path as FilePath, sync::Arc};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../tests/unit/model_provider_http.rs"]
mod tests;

const PROVIDERS: &str = "/api/v1/model-providers";
const PROVIDER: &str = "/api/v1/model-providers/{provider_id}";
const MODEL: &str = "/api/v1/model-providers/{provider_id}/model";
const CREDENTIAL: &str = "/api/v1/model-providers/{provider_id}/credential";
const MODEL_ROW: &str = "/api/v1/model-providers/{provider_id}/models/{model_id}";

pub(crate) fn routes() -> Router<crate::RouteState> {
    Router::new()
        .route(PROVIDERS, get(list).post(add))
        .route(PROVIDER, patch(edit).delete(remove))
        .route(MODEL, put(set_model).delete(clear_model))
        .route(CREDENTIAL, put(set_credential).delete(clear_credential))
        .route(MODEL_ROW, patch(set_model_row).delete(remove_model_row))
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
        .merge(provider_api::routes::<crate::RouteState, ManagementRequest>())
}

pub(crate) fn is_provider_read(method: &Method, path: &str) -> bool {
    provider_api::is_read(method, path)
        || matches!(*method, Method::GET | Method::HEAD) && path == PROVIDERS
}

pub(crate) fn is_provider_write(method: &Method, path: &str) -> bool {
    provider_api::is_write(method, path)
        || matches!(
            (method, path),
            (&Method::POST, PROVIDERS)
                | (&Method::PATCH | &Method::DELETE, PROVIDER | MODEL_ROW)
                | (&Method::PUT | &Method::DELETE, MODEL | CREDENTIAL)
        )
}

pub(crate) struct ProviderManagement {
    settings: ServiceRef<ModelProviderSettings>,
    providers: Arc<ManagedProviders>,
}

impl ProviderManagement {
    pub(crate) fn new(
        settings: ServiceRef<ModelProviderSettings>,
        startup_bytes: Option<&[u8]>,
    ) -> io::Result<Self> {
        let document = startup_bytes
            .map(parse_file)
            .transpose()
            .map_err(|_| io::Error::other("could not read the initial provider settings"))?
            .unwrap_or_default();
        let providers = ManagedProviders::new(
            document,
            ProviderManagementPolicy {
                valid_base_url: HttpsModelGateway::is_supported_base_url,
                has_environment_credential: |name| {
                    std::env::var(name)
                        .ok()
                        .map(Zeroizing::new)
                        .is_some_and(|value| !value.trim().is_empty())
                },
                profile_available: |profile| HttpsCodecRegistry::builtins().contains(profile),
                protect_credential: settings_model_credentials::encrypt,
            },
        )?;
        Ok(Self {
            settings,
            providers: Arc::new(providers),
        })
    }

    #[cfg(test)]
    pub(crate) fn publish_project(
        &self,
        scope: &ModelRouteScope,
        bytes: Option<&[u8]>,
        publish_routes: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let document = bytes
            .map(parse_file)
            .transpose()
            .map_err(|_| io::Error::other("could not read workspace provider settings"))?;
        self.providers
            .publish_project(scope, document.as_ref(), publish_routes)
    }

    pub(crate) fn published_settings(&self) -> Arc<ManagedProviders> {
        self.providers.clone()
    }

    pub(crate) fn model_display_name(&self, model: &ModelRef) -> io::Result<Option<String>> {
        self.model_display_name_for(None, model)
    }

    pub(crate) fn model_display_name_for(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> io::Result<Option<String>> {
        self.providers.model_display_name(scope, model)
    }

    pub(crate) fn model_display_names(
        &self,
        scope: &ModelRouteScope,
    ) -> io::Result<BTreeMap<String, BTreeMap<String, String>>> {
        self.providers.model_display_names(scope)
    }
}

struct LockedSettings(ModelProviderWrite);

impl LockedProviderSettings for LockedSettings {
    fn document(&self) -> Option<&Document> {
        self.0.document()
    }

    fn commit(&mut self, draft: Document) -> Result<(), SettingsError> {
        self.0.commit(draft)
    }

    fn read_committed(&self) -> Result<Option<Document>, SettingsError> {
        Ok(self.0.document().cloned())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagementQuery {
    workspace: Option<String>,
    directory: Option<String>,
}

struct ManagementRequest {
    state: ServerState,
    headers: HeaderMap,
    query: ManagementQuery,
}

impl FromRequestParts<crate::RouteState> for ManagementRequest {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &crate::RouteState,
    ) -> Result<Self, Response> {
        let Query(query) = Query::from_request_parts(parts, state)
            .await
            .map_err(|_| store_error(StoreError::InvalidRequest))?;
        Ok(Self {
            state: axum::extract::FromRef::from_ref(state),
            headers: parts.headers.clone(),
            query,
        })
    }
}

impl ManagementRequest {
    fn project_file(&self, required: TokenScope) -> Result<Option<ProjectModelSettings>, Response> {
        let identity = self
            .state
            .identify(&self.headers, required)
            .ok_or_else(|| {
                let known = self
                    .state
                    .identify(&self.headers, TokenScope::ProvidersRead)
                    .is_some()
                    || self
                        .state
                        .identify(&self.headers, TokenScope::ProvidersWrite)
                        .is_some()
                    || identify_other_scope(&self.state, &self.headers).is_some();
                if known {
                    failure(
                        StatusCode::FORBIDDEN,
                        "provider_scope_required",
                        "Provider scope is required",
                    )
                } else {
                    failure(
                        StatusCode::UNAUTHORIZED,
                        "permission_denied",
                        "Bearer token required",
                    )
                }
            })?;
        let root = resolve_model_workspace(
            &self.state,
            identity.session_owner(),
            self.query.workspace.as_deref(),
            self.query.directory.as_deref(),
        )
        .map_err(ModelHttpError::from)
        .map_err(IntoResponse::into_response)?;
        root.map(|(scope, root)| {
            if root == "." && scope.workspace_id.as_deref() == Some("workspace-local") {
                return Ok(None);
            }
            ProjectModelSettings::resolve(FilePath::new(&root))
                .map(Some)
                .map_err(|_| unavailable())
        })
        .transpose()
        .map(Option::flatten)
    }
}

impl ProviderManagement {
    pub(crate) fn project_document(
        &self,
        file: Option<&ProjectModelSettings>,
    ) -> Result<Option<Document>, SettingsError> {
        let Some(file) = file else { return Ok(None) };
        self.settings
            .call(|service, _| service.project_snapshot(file))
            .map_err(|_| {
                SettingsError::Unavailable("model provider settings are unavailable".into())
            })?
    }
}

async fn list(request: ManagementRequest) -> Response {
    match provider_summaries(request).await {
        Ok(providers) => ([(header::CACHE_CONTROL, "no-store")], Json(providers)).into_response(),
        Err(error) => error,
    }
}

async fn provider_summaries(request: ManagementRequest) -> Result<Vec<ProviderSummary>, Response> {
    tokio::task::spawn_blocking(move || {
        let file = request.project_file(TokenScope::ProvidersRead)?;
        let management = request
            .state
            .model_provider_management
            .as_ref()
            .ok_or_else(unavailable)?;
        management
            .providers
            .list(|| management.project_document(file.as_ref()))
            .map_err(management_error)
    })
    .await
    .map_err(|_| unavailable())?
}

async fn apply(request: ManagementRequest, id: String, mutation: ProviderMutation) -> Response {
    match apply_change(request, id, mutation).await {
        Ok(Ok(())) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": true})),
        )
            .into_response(),
        Ok(Err(error)) => management_error(error),
        Err(error) => error,
    }
}

async fn apply_change(
    request: ManagementRequest,
    id: String,
    mutation: ProviderMutation,
) -> Result<Result<(), ProviderManagementError>, Response> {
    let prepare = tokio::task::spawn_blocking(move || {
        let file = request.project_file(TokenScope::ProvidersWrite)?;
        let state = &request.state;
        let management = state
            .model_provider_management
            .clone()
            .ok_or_else(unavailable)?;
        let custom = state.active_custom_models.clone().ok_or_else(unavailable)?;
        let catalog = state.model_catalog_handle().ok_or_else(unavailable)?;
        Ok::<_, Response>((file, management, custom, catalog))
    })
    .await;
    let (file, management, custom, catalog) = prepare.map_err(|_| unavailable())??;
    let write = management
        .settings
        .call_async(|service, _| async move { service.lock_user().await })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    Ok(management
        .published_settings()
        .apply_and_publish(
            custom,
            catalog,
            SETTINGS_MODEL_CONNECTIONS,
            (id, mutation),
            move || Ok(LockedSettings(write)),
            move || management.project_document(file.as_ref()),
        )
        .await)
}

impl ProviderRequest for ManagementRequest {
    async fn mutate(self, id: String, mutation: ProviderMutation) -> Result<(), Response> {
        apply_change(self, id, mutation)
            .await?
            .map_err(v2_management_error)
    }

    async fn credential_status(self, id: String) -> Result<bool, Response> {
        provider_summaries(self)
            .await?
            .iter()
            .find_map(|provider| provider.credential_status(&id))
            .ok_or_else(|| {
                v2_management_error(ProviderManagementError::Mutation(StoreError::NotFound))
            })
    }

    async fn probe(
        self,
        body: ProviderTestRequest,
    ) -> Result<Result<ProbeReply, ProbeError>, Response> {
        crate::model_probe::run_probe(
            self.state,
            self.headers,
            self.query.workspace,
            self.query.directory,
            (body.provider, Some(body.model), body.prompt),
        )
        .await
    }
}

fn v2_management_error(error: ProviderManagementError) -> Response {
    let ProviderManagementError::Mutation(error) = error else {
        return management_error(error);
    };
    let status = match error {
        StoreError::NotFound => StatusCode::NOT_FOUND,
        StoreError::BuiltIn | StoreError::LegacyReadOnly | StoreError::ProjectOverride => {
            StatusCode::FORBIDDEN
        }
        StoreError::AlreadyExists => StatusCode::CONFLICT,
        StoreError::InvalidRequest => StatusCode::BAD_REQUEST,
        StoreError::InvalidDocument | StoreError::CredentialUnavailable => {
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ProviderCrudResponse {
            success: false,
            message: error.reason().into(),
            data: None,
        }),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddProvider {
    provider_id: String,
    #[serde(rename = "apiBaseUrl")]
    api_base_url: String,
    protocol: Option<String>,
    credential_ref: Option<ProviderCredential>,
    retry: Option<ProviderRetry>,
}

async fn add(request: ManagementRequest, WriteJson(body): WriteJson<AddProvider>) -> Response {
    apply(
        request,
        body.provider_id,
        ProviderMutation::Add(ProviderPatch {
            api_base_url: Some(body.api_base_url),
            protocol: body.protocol,
            credential_ref: body.credential_ref,
            retry: body.retry,
            ..Default::default()
        }),
    )
    .await
}

async fn edit(
    request: ManagementRequest,
    Path(id): Path<String>,
    WriteJson(patch): WriteJson<ProviderPatch>,
) -> Response {
    apply(request, id, ProviderMutation::Edit(patch)).await
}

async fn remove(request: ManagementRequest, Path(id): Path<String>) -> Response {
    apply(request, id, ProviderMutation::Remove).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetModel {
    model: String,
}

async fn set_model(
    request: ManagementRequest,
    Path(id): Path<String>,
    WriteJson(body): WriteJson<SetModel>,
) -> Response {
    apply(request, id, ProviderMutation::SetModel(body.model)).await
}

async fn clear_model(request: ManagementRequest, Path(id): Path<String>) -> Response {
    apply(request, id, ProviderMutation::ClearModel).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetCredential {
    credential_ref: Option<ProviderCredential>,
}

async fn set_credential(
    request: ManagementRequest,
    Path(id): Path<String>,
    WriteJson(body): WriteJson<SetCredential>,
) -> Response {
    apply(
        request,
        id,
        ProviderMutation::SetCredential(body.credential_ref),
    )
    .await
}

async fn clear_credential(request: ManagementRequest, Path(id): Path<String>) -> Response {
    apply(request, id, ProviderMutation::ClearCredential).await
}

async fn set_model_row(
    request: ManagementRequest,
    Path((id, model)): Path<(String, String)>,
    WriteJson(patch): WriteJson<ModelRowPatch>,
) -> Response {
    apply(request, id, ProviderMutation::SetModelRow(model, patch)).await
}

async fn remove_model_row(
    request: ManagementRequest,
    Path((id, model)): Path<(String, String)>,
) -> Response {
    apply(request, id, ProviderMutation::RemoveModelRow(model)).await
}

fn unavailable() -> Response {
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "provider_settings_unavailable",
        "Provider settings are unavailable",
    )
}

fn store_error(error: StoreError) -> Response {
    let status = match error {
        StoreError::InvalidRequest => StatusCode::BAD_REQUEST,
        StoreError::InvalidDocument | StoreError::CredentialUnavailable => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::OK,
    };
    failure(status, error.code(), error.reason())
}

fn management_error(error: ProviderManagementError) -> Response {
    match error {
        ProviderManagementError::Unavailable => unavailable(),
        ProviderManagementError::Mutation(error) => store_error(error),
        ProviderManagementError::InvalidSettings => failure(
            StatusCode::BAD_REQUEST,
            "provider_invalid_settings",
            "The resulting provider configuration cannot be used",
        ),
        ProviderManagementError::ProjectChanged => failure(
            StatusCode::CONFLICT,
            "provider_project_changed",
            "Workspace provider settings changed during this request",
        ),
        ProviderManagementError::PublishFailed => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "provider_publish_failed",
            "Provider settings were saved but initial model publication failed",
        ),
    }
}

fn failure(status: StatusCode, code: &'static str, reason: &'static str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"ok": false, "code": code, "reason": reason})),
    )
        .into_response()
}
