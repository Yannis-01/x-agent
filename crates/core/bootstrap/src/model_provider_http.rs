//! Settings-backed management for community model providers.

use crate::{
    ServerState,
    device_credentials::TokenScope,
    model_http::{identify_other_scope, resolve_model_workspace},
    service::{prepare_settings_models, settings_model_credentials},
    write_json::WriteJson,
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Query},
    http::{HeaderMap, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, patch, put},
};
use codeagent_plugin_configuration_and_feature_flags::settings::{
    document::parse_file, storage::FileTarget,
};
use codeagent_plugin_model_custom::provider_store::{
    self, DeclaredCandidate, DeclaredCandidates, ModelRowPatch, ProviderCredential,
    ProviderMutation, ProviderPatch, ProviderRetry, StoreError,
};
use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
use configuration_and_feature_flags_contracts::settings::{
    Document, SettingsError, WritableSource,
};
use core_contracts::ModelRouteScope;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    io,
    path::Path as FilePath,
    sync::Mutex,
    time::Duration,
};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../tests/unit/model_provider_http.rs"]
mod tests;

const PROVIDERS: &str = "/api/v1/model-providers";
const PROVIDER: &str = "/api/v1/model-providers/{provider_id}";
const MODEL: &str = "/api/v1/model-providers/{provider_id}/model";
const CREDENTIAL: &str = "/api/v1/model-providers/{provider_id}/credential";
const MODEL_ROW: &str = "/api/v1/model-providers/{provider_id}/models/{model_id}";

pub(crate) fn routes() -> Router<ServerState> {
    Router::new()
        .route(PROVIDERS, get(list).post(add))
        .route(PROVIDER, patch(edit).delete(remove))
        .route(MODEL, put(set_model).delete(clear_model))
        .route(CREDENTIAL, put(set_credential).delete(clear_credential))
        .route(MODEL_ROW, patch(set_model_row).delete(remove_model_row))
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
}

pub(crate) fn is_provider_read(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD) && path == PROVIDERS
}

pub(crate) fn is_provider_write(method: &Method, path: &str) -> bool {
    matches!(
        (method, path),
        (&Method::POST, PROVIDERS)
            | (&Method::PATCH | &Method::DELETE, PROVIDER | MODEL_ROW)
            | (&Method::PUT | &Method::DELETE, MODEL | CREDENTIAL)
    )
}

pub(crate) struct ProviderManagement {
    user: FileTarget,
    published: Mutex<PublishedSettings>,
}

struct PublishedSettings {
    document: Document,
    declared: DeclaredCandidates,
    projects: BTreeMap<ModelRouteScope, DeclaredCandidates>,
    publication_pending: bool,
}

impl ProviderManagement {
    pub(crate) fn new(user_root: &FilePath, startup_bytes: Option<&[u8]>) -> io::Result<Self> {
        let user = FileTarget::resolve(user_root, FilePath::new("settings.json"))
            .map_err(|_| io::Error::other("could not resolve the user Settings file"))?;
        let document = startup_bytes
            .map(parse_file)
            .transpose()
            .map_err(|_| io::Error::other("could not read the initial provider settings"))?
            .unwrap_or_default();
        let declared = declarations(&document, true)?;
        Ok(Self {
            user,
            published: Mutex::new(PublishedSettings {
                document,
                declared,
                projects: BTreeMap::new(),
                publication_pending: false,
            }),
        })
    }

    /// Commit diagnostics only when the corresponding scoped routes publish.
    pub(crate) fn publish_project(
        &self,
        scope: &ModelRouteScope,
        bytes: Option<&[u8]>,
        publish_routes: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let declared = bytes
            .map(|bytes| {
                let document = parse_file(bytes)
                    .map_err(|_| io::Error::other("could not read workspace provider settings"))?;
                declarations(&document, false)
            })
            .transpose()?;
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        publish_routes()?;
        if let Some(declared) = declared {
            published.projects.insert(scope.clone(), declared);
        } else {
            published.projects.remove(scope);
        }
        Ok(())
    }

    pub(crate) fn with_catalog_declarations<T>(
        &self,
        scope: Option<&ModelRouteScope>,
        project: impl FnOnce(BTreeMap<String, DeclaredCandidate>) -> T,
    ) -> io::Result<T> {
        let published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        let mut declared = published.declared.providers.clone();
        if let Some(overlay) = scope.and_then(|scope| published.projects.get(scope)) {
            declared.retain(|id, _| !overlay.legacy_provider_ids.contains(id));
            declared.extend(overlay.providers.clone());
        }
        Ok(project(declared))
    }

    pub(crate) fn probe_unavailable_reason(
        &self,
        scope: Option<&ModelRouteScope>,
        provider_id: &str,
    ) -> &'static str {
        self.with_catalog_declarations(scope, |declared| {
            declared
                .get(provider_id)
                .map_or("provider_not_found", |entry| {
                    entry.unavailable_reason.code()
                })
        })
        .unwrap_or("provider_unavailable")
    }

    fn apply(
        &self,
        state: &ServerState,
        project_file: Option<&FileTarget>,
        provider_id: &str,
        mutation: ProviderMutation,
    ) -> Result<(), Response> {
        let mut published = self.published.lock().map_err(|_| unavailable())?;
        let catalog = state.model_catalog().ok_or_else(unavailable)?;
        let custom = state
            .active_custom_models
            .as_ref()
            .ok_or_else(unavailable)?;

        // The config engine's physical lock serializes other writers to this file too.
        // Keep it held across the commit and runtime publication.
        let mut file = self
            .user
            .lock(WritableSource::User, Duration::from_secs(2))
            .map_err(|_| unavailable())?;
        let project = project_document(project_file)?;
        let current = file.document().cloned().unwrap_or_default();
        let mut draft = current.clone();
        provider_store::apply(
            &mut draft,
            project.as_ref(),
            provider_id,
            mutation,
            HttpsModelGateway::is_supported_base_url,
            settings_model_credentials::encrypt,
        )
        .map_err(store_error)?;
        if draft == current && !published.publication_pending {
            return Ok(());
        }
        let declared = declarations(&draft, true).map_err(|_| unavailable())?;
        let prepare = |document: &Document| {
            let bytes = Zeroizing::new(serde_json::to_vec(document)?);
            prepare_settings_models(Some(bytes.as_slice()))
        };
        let (default, registrations) = match prepare(&draft).map_err(|_| {
            failure(
                StatusCode::BAD_REQUEST,
                "provider_invalid_settings",
                "The resulting provider configuration cannot be used",
            )
        })? {
            Some((default, registrations)) => (Some(default), registrations),
            None => (None, Vec::new()),
        };
        if project != project_document(project_file)? {
            return Err(failure(
                StatusCode::CONFLICT,
                "provider_project_changed",
                "Workspace provider settings changed during this request",
            ));
        }
        if let Err(error) = file.commit(draft.clone()) {
            if matches!(error, SettingsError::CommitUnconfirmed { .. }) {
                published.publication_pending = true;
            }
            return Err(unavailable());
        }
        if custom
            .replace_deployment(catalog, default, registrations)
            .is_ok()
        {
            published.document = draft;
            published.declared = declared;
            published.publication_pending = false;
            return Ok(());
        }

        // A failed publication leaves the previous runtime generation intact. Rebuild
        // from the committed file to reconcile rather than publishing a stale draft.
        published.publication_pending = true;
        if let Ok(Some(committed)) = self.user.read()
            && let Ok(prepared) = prepare(&committed)
            && let Ok(declared) = declarations(&committed, true)
        {
            let (default, registrations) = match prepared {
                Some((default, registrations)) => (Some(default), registrations),
                None => (None, Vec::new()),
            };
            if custom
                .replace_deployment(catalog, default, registrations)
                .is_ok()
            {
                published.document = committed;
                published.declared = declared;
                published.publication_pending = false;
            }
        }
        Err(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "provider_publish_failed",
            "Provider settings were saved but initial model publication failed",
        ))
    }
}

fn declarations(document: &Document, user_scope: bool) -> io::Result<DeclaredCandidates> {
    provider_store::declared_candidates_with_profiles(
        document,
        HttpsModelGateway::is_supported_base_url,
        |name| {
            user_scope
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && std::env::var(name)
                    .ok()
                    .map(Zeroizing::new)
                    .is_some_and(|value| !value.trim().is_empty())
        },
        |profile| HttpsCodecRegistry::builtins().contains(profile),
    )
    .map_err(|_| io::Error::other("could not inspect provider settings"))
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

impl FromRequestParts<ServerState> for ManagementRequest {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &ServerState) -> Result<Self, Response> {
        let Query(query) = Query::from_request_parts(parts, state)
            .await
            .map_err(|_| store_error(StoreError::InvalidRequest))?;
        Ok(Self {
            state: state.clone(),
            headers: parts.headers.clone(),
            query,
        })
    }
}

impl ManagementRequest {
    fn project_file(&self, required: TokenScope) -> Result<Option<FileTarget>, Response> {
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
        .map_err(IntoResponse::into_response)?;
        root.map(|(scope, root)| {
            if root == "." && scope.workspace_id.as_deref() == Some("workspace-local") {
                return Ok(None);
            }
            FileTarget::resolve(
                FilePath::new(&root),
                FilePath::new(".cac/settings.local.json"),
            )
            .map(Some)
            .map_err(|_| unavailable())
        })
        .transpose()
        .map(Option::flatten)
    }
}

fn project_document(file: Option<&FileTarget>) -> Result<Option<Document>, Response> {
    file.map(FileTarget::read)
        .transpose()
        .map(Option::flatten)
        .map_err(|_| unavailable())
}

async fn list(request: ManagementRequest) -> Response {
    run_blocking(move || {
        let file = request.project_file(TokenScope::ProvidersRead)?;
        let management = request
            .state
            .model_provider_management
            .as_ref()
            .ok_or_else(unavailable)?;
        let published = management.published.lock().map_err(|_| unavailable())?;
        let project = project_document(file.as_ref())?;
        let providers = provider_store::summaries(
            &published.document,
            project.as_ref(),
            HttpsModelGateway::is_supported_base_url,
        )
        .map_err(store_error)?;
        Ok(([(header::CACHE_CONTROL, "no-store")], Json(providers)).into_response())
    })
    .await
}

async fn apply(request: ManagementRequest, id: String, mutation: ProviderMutation) -> Response {
    let custom = request.state.active_custom_models.clone();
    let response = run_blocking(move || {
        let file = request.project_file(TokenScope::ProvidersWrite)?;
        let management = request
            .state
            .model_provider_management
            .as_ref()
            .ok_or_else(unavailable)?;
        management.apply(&request.state, file.as_ref(), &id, mutation)?;
        Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"ok": true})),
        )
            .into_response())
    })
    .await;
    if response.status().is_success()
        && let Some(custom) = custom
    {
        custom.restore_catalogs().await;
    }
    response
}

async fn run_blocking(
    work: impl FnOnce() -> Result<Response, Response> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(response) | Err(response)) => response,
        Err(_) => unavailable(),
    }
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

fn failure(status: StatusCode, code: &'static str, reason: &'static str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"ok": false, "code": code, "reason": reason})),
    )
        .into_response()
}
