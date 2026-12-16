//! HTTP boundary for community model provider management and connectivity probes.
//!
//! The host access middleware authenticates every request and inserts
//! [`RequestPrincipal`]. These handlers only read that identity; token and CSRF
//! checks stay in the host.

use crate::{
    CustomModels, LockedProviderSettings, ProbeError, ProbeReply, ProviderManagement,
    ProviderManagementError,
    project_snapshot::SettingsModelConnections,
    provider_api::{self, ProviderRequest},
    provider_store::{
        ModelRowPatch, ProviderCredential, ProviderMutation, ProviderPatch, ProviderRetry,
        ProviderSummary, StoreError,
    },
};
use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Json, Method};
use axum::{
    body::Bytes,
    extract::{Extension, Path, Query, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use cordis_plugin_sdk::{Context, PluginRunContext, ServiceRef};
use core_contracts::ModelRouteScope;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use model_access_contracts::LlmRuntimeService;
use model_providers_contracts::{
    requests::provider::ProviderTestRequest, responses::provider::ProviderCrudResponse,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{future::Future, io, pin::Pin, sync::Arc};

const PROVIDERS: &str = "/api/v1/model-providers";
const PROVIDER: &str = "/api/v1/model-providers/{provider_id}";
const MODEL: &str = "/api/v1/model-providers/{provider_id}/model";
const CREDENTIAL: &str = "/api/v1/model-providers/{provider_id}/credential";
const MODEL_ROW: &str = "/api/v1/model-providers/{provider_id}/models/{model_id}";
const PROBE: &str = "/api/v1/model-providers/{provider_id}/test";

const PROVIDER_UNAVAILABLE: &str = "Provider settings are unavailable";
const PROBE_UNAVAILABLE: &str = "custom model service is unavailable";
const BODY_LIMIT: usize = 16 * 1024;
const PROBE_BODY_LIMIT: usize = 4096;

/// Routes served by this plugin even while it is not mounted.
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: PROVIDERS,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: PROVIDERS,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PATCH,
        path: PROVIDER,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: PROVIDER,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PUT,
        path: MODEL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: MODEL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PUT,
        path: CREDENTIAL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: CREDENTIAL,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PATCH,
        path: MODEL_ROW,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: MODEL_ROW,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: PROBE,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROBE_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/add",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PATCH,
        path: "/api/v2/provider/edit",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/provider/delete",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/model/add",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::PATCH,
        path: "/api/v2/provider/model/edit",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/provider/model/delete",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/auth/get",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/auth/set",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/auth/remove",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/enable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/disable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROVIDER_UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/provider/test",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: PROBE_UNAVAILABLE,
    },
];

/// A future that acquires the host Settings lock for one publication.
pub type LockedSettingsFuture = Pin<
    Box<dyn Future<Output = Result<Box<dyn LockedProviderSettings + Send>, SettingsError>> + Send>,
>;
/// Acquires the host user Settings lock.
pub type LockSettings = Arc<dyn Fn() -> LockedSettingsFuture + Send + Sync>;
/// Reads the model inputs for an authorized project root.
pub type ProjectSettings =
    Arc<dyn Fn(&str) -> Result<Option<Document>, SettingsError> + Send + Sync>;
/// Resolves the current inference service after the host has mounted it.
pub type ProbeRuntime = Arc<dyn Fn() -> Option<ServiceRef<LlmRuntimeService>> + Send + Sync>;

/// Host-owned state and callbacks needed by the provider HTTP boundary.
#[derive(Clone)]
pub struct HttpConfig {
    pub management: Option<Arc<ProviderManagement>>,
    pub connections: SettingsModelConnections,
    pub workspace: Arc<dyn ModelWorkspaceHost>,
    pub lock_settings: LockSettings,
    pub project_settings: ProjectSettings,
    pub probe_runtime: ProbeRuntime,
}

impl HttpConfig {
    /// Configuration for deployments that publish custom models without the
    /// Settings management service.
    pub fn probe_only(
        workspace: Arc<dyn ModelWorkspaceHost>,
        connections: SettingsModelConnections,
        probe_runtime: ProbeRuntime,
    ) -> Self {
        Self {
            management: None,
            connections,
            workspace,
            lock_settings: Arc::new(|| Box::pin(async { Err(settings_unavailable()) })),
            project_settings: Arc::new(|_| Err(settings_unavailable())),
            probe_runtime,
        }
    }
}

fn settings_unavailable() -> SettingsError {
    SettingsError::Unavailable("model provider settings are unavailable".into())
}

/// Resolves the model workspace visible to an authenticated caller.
pub trait ModelWorkspaceHost: Send + Sync + 'static {
    /// Applies the host's catalog authorization rules and loads project Settings.
    fn authorize_catalog_scope(
        &self,
        owner: Option<&str>,
        workspace: Option<&str>,
        directory: Option<&str>,
    ) -> Result<Option<ModelRouteScope>, ModelWorkspaceError>;

    /// Resolves a workspace selector to its model scope and root directory.
    fn resolve_workspace(
        &self,
        owner: Option<&str>,
        workspace: Option<&str>,
        directory: Option<&str>,
    ) -> Result<Option<(ModelRouteScope, String)>, ModelWorkspaceError>;
}

/// Failure to resolve a model workspace.
#[derive(Debug)]
pub enum ModelWorkspaceError {
    InvalidSelector,
    WorkspaceNotFound,
    Unavailable,
}

/// Whether the route is a provider read and therefore accepts `providers:read`.
pub fn is_provider_read(method: &Method, path: &str) -> bool {
    provider_api::is_read(method, path)
        || matches!(*method, Method::GET | Method::HEAD) && path == PROVIDERS
}

/// Whether the route changes provider state or probes a model and therefore
/// requires `providers:write`.
pub fn is_provider_write(method: &Method, path: &str) -> bool {
    provider_api::is_write(method, path)
        || matches!(
            (method, path),
            (&Method::POST, PROVIDERS)
                | (&Method::PATCH | &Method::DELETE, PROVIDER | MODEL_ROW)
                | (&Method::PUT | &Method::DELETE, MODEL | CREDENTIAL)
                | (&Method::POST, PROBE)
        )
}

pub(crate) struct HttpState {
    pub(crate) custom: Arc<CustomModels>,
    pub(crate) catalog: ServiceRef<model_access_contracts::services::LlmRuntime>,
    pub(crate) context: Context,
    pub(crate) management: Option<Arc<ProviderManagement>>,
    pub(crate) connections: SettingsModelConnections,
    pub(crate) workspace: Arc<dyn ModelWorkspaceHost>,
    pub(crate) lock_settings: LockSettings,
    pub(crate) project_settings: ProjectSettings,
    pub(crate) probe_runtime: ProbeRuntime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagementQuery {
    workspace: Option<String>,
    directory: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeRequest {
    #[serde(alias = "model_id")]
    model: Option<String>,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetModel {
    model: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetCredential {
    credential_ref: Option<ProviderCredential>,
}

/// Registers every route owned by this plugin for the current activation.
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    state: Arc<HttpState>,
) -> io::Result<()> {
    register_v1(ctx, registrar, state.clone())?;
    register_v2(ctx, registrar, state.clone())?;
    register_probe(ctx, registrar, state)
}

fn register_v1(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    state: Arc<HttpState>,
) -> io::Result<()> {
    let listing = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        PROVIDERS,
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<ManagementQuery>, QueryRejection>| {
            let state = listing.clone();
            async move {
                state
                    .list(principal.map(|Extension(principal)| principal), query)
                    .await
            }
        },
    )?;

    let adding = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        PROVIDERS,
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<ManagementQuery>, QueryRejection>,
              headers: HeaderMap,
              body: Bytes| {
            let state = adding.clone();
            async move {
                state
                    .add(
                        principal.map(|Extension(principal)| principal),
                        query,
                        &headers,
                        &body,
                    )
                    .await
            }
        },
    )?;

    let editing = state.clone();
    registrar.register(
        ctx,
        Method::PATCH,
        PROVIDER,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>,
              headers: HeaderMap,
              body: Bytes| {
            let state = editing.clone();
            async move {
                state
                    .edit(
                        principal.map(|Extension(principal)| principal),
                        query,
                        id,
                        &headers,
                        &body,
                    )
                    .await
            }
        },
    )?;

    let removing = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        PROVIDER,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>| {
            let state = removing.clone();
            async move {
                state
                    .remove(principal.map(|Extension(principal)| principal), query, id)
                    .await
            }
        },
    )?;

    let setting_model = state.clone();
    registrar.register(
        ctx,
        Method::PUT,
        MODEL,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>,
              headers: HeaderMap,
              body: Bytes| {
            let state = setting_model.clone();
            async move {
                state
                    .set_model(
                        principal.map(|Extension(principal)| principal),
                        query,
                        id,
                        &headers,
                        &body,
                    )
                    .await
            }
        },
    )?;

    let clearing_model = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        MODEL,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>| {
            let state = clearing_model.clone();
            async move {
                state
                    .clear_model(principal.map(|Extension(principal)| principal), query, id)
                    .await
            }
        },
    )?;

    let setting_credential = state.clone();
    registrar.register(
        ctx,
        Method::PUT,
        CREDENTIAL,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>,
              headers: HeaderMap,
              body: Bytes| {
            let state = setting_credential.clone();
            async move {
                state
                    .set_credential(
                        principal.map(|Extension(principal)| principal),
                        query,
                        id,
                        &headers,
                        &body,
                    )
                    .await
            }
        },
    )?;

    let clearing_credential = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        CREDENTIAL,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>| {
            let state = clearing_credential.clone();
            async move {
                state
                    .clear_credential(principal.map(|Extension(principal)| principal), query, id)
                    .await
            }
        },
    )?;

    let setting_row = state.clone();
    registrar.register(
        ctx,
        Method::PATCH,
        MODEL_ROW,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path((id, model)): Path<(String, String)>,
              query: Result<Query<ManagementQuery>, QueryRejection>,
              headers: HeaderMap,
              body: Bytes| {
            let state = setting_row.clone();
            async move {
                state
                    .set_model_row(
                        principal.map(|Extension(principal)| principal),
                        query,
                        id,
                        model,
                        &headers,
                        &body,
                    )
                    .await
            }
        },
    )?;

    let removing_row = state.clone();
    registrar.register(
        ctx,
        Method::DELETE,
        MODEL_ROW,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path((id, model)): Path<(String, String)>,
              query: Result<Query<ManagementQuery>, QueryRejection>| {
            let state = removing_row.clone();
            async move {
                state
                    .remove_model_row(
                        principal.map(|Extension(principal)| principal),
                        query,
                        id,
                        model,
                    )
                    .await
            }
        },
    )
}

fn register_v2(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    state: Arc<HttpState>,
) -> io::Result<()> {
    for (path, method, operation) in provider_api::ROUTES.iter() {
        let state = state.clone();
        let method = method.clone();
        let operation = *operation;
        registrar.register(
            ctx,
            method,
            path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  query: Result<Query<ManagementQuery>, QueryRejection>,
                  Json(body): Json<Value>| {
                let state = state.clone();
                async move {
                    let principal = match principal {
                        Some(Extension(principal)) => principal,
                        None => return unauthorized(),
                    };
                    let query = match parse_query(query) {
                        Ok(query) => query,
                        Err(response) => return response,
                    };
                    let request = ProviderRequestState {
                        state,
                        principal,
                        query,
                    };
                    match provider_api::dispatch(request, operation, body).await {
                        Ok(response) | Err(response) => response,
                    }
                }
            },
        )?;
    }
    Ok(())
}

fn register_probe(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    state: Arc<HttpState>,
) -> io::Result<()> {
    let probing = state;
    registrar.register(
        ctx,
        Method::POST,
        PROBE,
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(provider_id): Path<String>,
              query: Result<Query<ManagementQuery>, QueryRejection>,
              body: Bytes| {
            let state = probing.clone();
            async move {
                state
                    .test_provider(
                        principal.map(|Extension(principal)| principal),
                        provider_id,
                        query,
                        &body,
                    )
                    .await
            }
        },
    )
}

struct ProviderRequestState {
    state: Arc<HttpState>,
    principal: RequestPrincipal,
    query: ManagementQuery,
}

impl ProviderRequest for ProviderRequestState {
    async fn mutate(self, id: String, mutation: ProviderMutation) -> Result<(), Response> {
        self.state
            .apply_change(self.principal, self.query, id, mutation)
            .await?
            .map_err(v2_management_error)
    }

    async fn credential_status(self, id: String) -> Result<bool, Response> {
        self.state
            .provider_summaries(&self.principal, &self.query)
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
        self.state
            .run_probe(
                self.principal,
                self.query.workspace,
                self.query.directory,
                (body.provider, Some(body.model), body.prompt),
            )
            .await
    }
}

impl HttpState {
    async fn list(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
    ) -> Response {
        let principal = match principal {
            Some(principal) => principal,
            None => return unauthorized(),
        };
        let query = match parse_query(query) {
            Ok(query) => query,
            Err(response) => return response,
        };
        match self.provider_summaries(&principal, &query).await {
            Ok(providers) => {
                ([(header::CACHE_CONTROL, "no-store")], Json(providers)).into_response()
            }
            Err(error) => error,
        }
    }

    async fn provider_summaries(
        &self,
        principal: &RequestPrincipal,
        query: &ManagementQuery,
    ) -> Result<Vec<ProviderSummary>, Response> {
        let root = self.project_root(principal, query).await?;
        let management = self.management.clone().ok_or_else(unavailable)?;
        let project_settings = self.project_settings.clone();
        tokio::task::spawn_blocking(move || {
            let document = match root {
                Some(root) => project_settings(&root).map_err(|_| unavailable())?,
                None => None,
            };
            management
                .list(move || Ok(document))
                .map_err(management_error)
        })
        .await
        .map_err(|_| unavailable())?
    }

    async fn add(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Response {
        let Ok(body) = parse_body::<AddProvider>(headers, body) else {
            return invalid_body();
        };
        self.apply(
            principal,
            query,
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
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Response {
        let Ok(patch) = parse_body::<ProviderPatch>(headers, body) else {
            return invalid_body();
        };
        self.apply(principal, query, id, ProviderMutation::Edit(patch))
            .await
    }

    async fn remove(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
    ) -> Response {
        self.apply(principal, query, id, ProviderMutation::Remove)
            .await
    }

    async fn set_model(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Response {
        let Ok(body) = parse_body::<SetModel>(headers, body) else {
            return invalid_body();
        };
        self.apply(principal, query, id, ProviderMutation::SetModel(body.model))
            .await
    }

    async fn clear_model(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
    ) -> Response {
        self.apply(principal, query, id, ProviderMutation::ClearModel)
            .await
    }

    async fn set_credential(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Response {
        let Ok(body) = parse_body::<SetCredential>(headers, body) else {
            return invalid_body();
        };
        self.apply(
            principal,
            query,
            id,
            ProviderMutation::SetCredential(body.credential_ref),
        )
        .await
    }

    async fn clear_credential(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
    ) -> Response {
        self.apply(principal, query, id, ProviderMutation::ClearCredential)
            .await
    }

    async fn set_model_row(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
        model: String,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Response {
        let Ok(patch) = parse_body::<ModelRowPatch>(headers, body) else {
            return invalid_body();
        };
        self.apply(
            principal,
            query,
            id,
            ProviderMutation::SetModelRow(model, patch),
        )
        .await
    }

    async fn remove_model_row(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
        model: String,
    ) -> Response {
        self.apply(
            principal,
            query,
            id,
            ProviderMutation::RemoveModelRow(model),
        )
        .await
    }

    async fn apply(
        &self,
        principal: Option<RequestPrincipal>,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        id: String,
        mutation: ProviderMutation,
    ) -> Response {
        let principal = match principal {
            Some(principal) => principal,
            None => return unauthorized(),
        };
        let query = match parse_query(query) {
            Ok(query) => query,
            Err(response) => return response,
        };
        match self.apply_change(principal, query, id, mutation).await {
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
        &self,
        principal: RequestPrincipal,
        query: ManagementQuery,
        id: String,
        mutation: ProviderMutation,
    ) -> Result<Result<(), ProviderManagementError>, Response> {
        let root = self.project_root(&principal, &query).await?;
        let management = self.management.clone().ok_or_else(unavailable)?;
        let catalog = self
            .catalog
            .clone()
            .trace(self.context.clone())
            .original()
            .clone();
        let write = (self.lock_settings)().await.map_err(|_| unavailable())?;
        let project_settings = self.project_settings.clone();
        let project_document = move || match &root {
            Some(root) => project_settings(root),
            None => Ok(None),
        };
        Ok(management
            .apply_and_publish(
                self.custom.clone(),
                catalog,
                self.connections,
                (id, mutation),
                move || Ok(write),
                project_document,
            )
            .await)
    }

    async fn project_root(
        &self,
        principal: &RequestPrincipal,
        query: &ManagementQuery,
    ) -> Result<Option<String>, Response> {
        let owner = match principal {
            RequestPrincipal::Launcher => None,
            RequestPrincipal::Device { owner_id } => Some(owner_id.clone()),
        };
        let workspace = self.workspace.clone();
        let selector = query.workspace.clone();
        let directory = query.directory.clone();
        let resolved = tokio::task::spawn_blocking(move || {
            workspace.resolve_workspace(owner.as_deref(), selector.as_deref(), directory.as_deref())
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(scope_error)?;
        Ok(match resolved {
            Some((scope, root)) => {
                if root == "." && scope.workspace_id.as_deref() == Some("workspace-local") {
                    None
                } else {
                    Some(root)
                }
            }
            None => None,
        })
    }

    async fn run_probe(
        &self,
        principal: RequestPrincipal,
        workspace: Option<String>,
        directory: Option<String>,
        target: (String, Option<String>, Option<String>),
    ) -> Result<Result<ProbeReply, ProbeError>, Response> {
        let owner = match principal {
            RequestPrincipal::Launcher => None,
            RequestPrincipal::Device { owner_id } => Some(owner_id),
        };
        let workspace_host = self.workspace.clone();
        let scope_owner = owner.clone();
        let validated = tokio::task::spawn_blocking(move || {
            workspace_host.authorize_catalog_scope(
                scope_owner.as_deref(),
                workspace.as_deref(),
                directory.as_deref(),
            )
        })
        .await;
        let scope = match validated {
            Ok(Ok(scope)) => scope,
            Ok(Err(error)) => return Err(scope_error(error)),
            Err(_) => return Err(StatusCode::SERVICE_UNAVAILABLE.into_response()),
        };
        let Some(runtime) = (self.probe_runtime)() else {
            return Ok(Err(ProbeError::Failed(PROBE_UNAVAILABLE)));
        };
        let catalog = self.catalog.clone();
        let custom = self.custom.clone();
        let management = self.management.clone();
        let probe_owner = owner.clone();
        let probe_scope = scope.clone();
        let probed = catalog
            .call_async(move |catalog, _| {
                let runtime = runtime.clone();
                let custom = custom.clone();
                let management = management.clone();
                let owner = probe_owner.clone();
                let scope = probe_scope.clone();
                async move {
                    runtime
                        .call_async(move |runtime, _| {
                            let custom = custom.clone();
                            let management = management.clone();
                            let owner = owner.clone();
                            let scope = scope.clone();
                            async move {
                                custom
                                    .probe_catalog(
                                        &catalog,
                                        &runtime,
                                        management.as_deref(),
                                        owner.as_deref(),
                                        scope.as_ref(),
                                        target,
                                    )
                                    .await
                            }
                        })
                        .await
                }
            })
            .await;
        Ok(match probed {
            Ok(Ok(Ok(reply))) => Ok(reply),
            Ok(Ok(Err(error))) => Err(error),
            _ => Err(ProbeError::Failed(PROBE_UNAVAILABLE)),
        })
    }

    async fn test_provider(
        &self,
        principal: Option<RequestPrincipal>,
        provider_id: String,
        query: Result<Query<ManagementQuery>, QueryRejection>,
        body: &Bytes,
    ) -> Response {
        let query = match query {
            Ok(Query(query)) => query,
            Err(error) => return error.into_response(),
        };
        if body.len() > PROBE_BODY_LIMIT {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let request = if body.is_empty() {
            ProbeRequest::default()
        } else {
            match serde_json::from_slice::<ProbeRequest>(body) {
                Ok(request) => request,
                Err(_) => return StatusCode::BAD_REQUEST.into_response(),
            }
        };
        let principal = match principal {
            Some(principal) => principal,
            None => return unauthorized(),
        };
        let reply = match self
            .run_probe(
                principal,
                query.workspace,
                query.directory,
                (provider_id, request.model, None),
            )
            .await
        {
            Ok(reply) => reply,
            Err(error) => return error,
        };
        match reply {
            Ok(ProbeReply { text, elapsed_ms }) => report(json!({
                "ok": true,
                "text": text,
                "elapsed_ms": elapsed_ms,
            })),
            Err(ProbeError::InvalidModel) => StatusCode::BAD_REQUEST.into_response(),
            Err(ProbeError::Failed(reason)) => failed(reason),
            Err(ProbeError::CallFailed(public)) => report(json!({
                "ok": false,
                "reason": format!("Test failed: {}", public.code),
                "error": public,
            })),
        }
    }
}

fn parse_query(
    query: Result<Query<ManagementQuery>, QueryRejection>,
) -> Result<ManagementQuery, Response> {
    query
        .map(|Query(query)| query)
        .map_err(|_| store_error(StoreError::InvalidRequest))
}

fn parse_body<T: DeserializeOwned>(headers: &HeaderMap, body: &Bytes) -> Result<T, Response> {
    if body.len() > BODY_LIMIT {
        return Err(body_error(StatusCode::PAYLOAD_TOO_LARGE));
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
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn unavailable() -> Response {
    failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "provider_settings_unavailable",
        PROVIDER_UNAVAILABLE,
    )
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

fn v2_management_error(error: ProviderManagementError) -> Response {
    let ProviderManagementError::Mutation(error) = error else {
        return management_error(error);
    };
    let status = match error {
        StoreError::NotFound => StatusCode::NOT_FOUND,
        StoreError::BuiltIn
        | StoreError::LegacyReadOnly
        | StoreError::ProjectOverride
        | StoreError::FlagOverride => StatusCode::FORBIDDEN,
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

fn failure(status: StatusCode, code: &'static str, reason: &'static str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"ok": false, "code": code, "reason": reason})),
    )
        .into_response()
}

fn scope_error(error: ModelWorkspaceError) -> Response {
    let (status, code, detail) = match error {
        ModelWorkspaceError::InvalidSelector => (
            StatusCode::BAD_REQUEST,
            "config.invalid_request",
            "invalid provider catalog query",
        ),
        ModelWorkspaceError::WorkspaceNotFound => {
            (StatusCode::NOT_FOUND, "not_found", "workspace not found")
        }
        ModelWorkspaceError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "model service is unavailable",
        ),
    };
    (
        status,
        Json(
            ErrorResponse::new(code, detail, status == StatusCode::SERVICE_UNAVAILABLE)
                .with_status(status),
        ),
    )
        .into_response()
}

fn failed(reason: &str) -> Response {
    report(json!({"ok": false, "reason": format!("Test failed: {reason}")}))
}

fn report(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}
