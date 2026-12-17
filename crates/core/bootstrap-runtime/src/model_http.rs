//! Host-side authorization for the model catalog and selection HTTP routes.
//!
//! The HTTP handlers live in the `model-selection` plugin. This module keeps
//! the composition root's token, workspace and desktop-installation rules that
//! the plugin receives through callbacks.

use crate::{
    ErrorResponse, RequestIdentity, ServerState,
    device_credentials::TokenScope,
    model_scope::{
        CatalogScopeResolution, ModelScopeError, authorize_desktop_catalog_scope,
        authorize_model_scope, launcher_catalog_scope, resident_selector,
    },
};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
pub use codeagent_plugin_model_selection::ModelCatalogQuery;
use codeagent_plugin_model_selection::{CatalogAuthorization, CatalogCaller};
use context_management_contracts::session::{
    SessionError,
    service::{SessionService, SessionWorktreeService},
};
use core_contracts::{ModelRouteScope, SessionId};
use model_access_contracts::ModelSelectionError;
use std::path::{Path as FsPath, PathBuf};

pub(crate) const CATALOG_PATH: &str = "/api/v2/config/providers";
pub(crate) const MODELS_PATH: &str = "/api/v1/models";
pub(crate) const DEFAULT_MODEL_PATH: &str = "/api/v1/preferences/default-model";

// The session controller owns these routes. Follow its versioned contracts.
fn is_session_creation(path: &str) -> bool {
    use agent_plugin_http::Version;
    static PATHS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        [Version::V1, Version::V2]
            .into_iter()
            .filter_map(|version| {
                version
                    .builtin_contracts()
                    .find(|op| op.id == "session.create")
                    .map(|op| format!("{}{}", version.prefix(), op.path))
            })
            .collect()
    });
    PATHS.iter().any(|candidate| path == candidate)
}

/// Resolve the authorized workspace before model selection. This supplies a
/// scope only. An explicit model is validated within it. Otherwise the selector
/// uses the workspace selection before personal and deployment defaults.
/// An empty catalog still permits session creation without a stored model.
pub(crate) async fn launcher_project(
    State(inputs): State<crate::model_scope::ModelScopeInputs>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
    if request.method() == axum::http::Method::POST
        && is_session_creation(request.uri().path())
        && let Ok(Query(query)) =
            Query::<core_wire::requests::session::SessionCreateQuery>::try_from_uri(request.uri())
        && (query.workspace.is_some() || query.directory.is_some())
    {
        let resolved = match request.extensions().get::<RequestPrincipal>() {
            Some(RequestPrincipal::Launcher) => {
                match crate::model_scope::LauncherProjects::from_inputs(&inputs) {
                    Some(projects) => {
                        projects
                            .for_creation(query.workspace, query.directory)
                            .await
                    }
                    None => Ok(None),
                }
            }
            Some(RequestPrincipal::Device { owner_id })
                if owner_id == "local-user"
                    && request.extensions().get::<NativeResidentClient>().is_some()
                    && resident_selector(query.workspace.as_deref())
                    && (query.workspace.is_some()
                        || query
                            .directory
                            .as_deref()
                            .is_some_and(|path| FsPath::new(path).is_absolute())) =>
            {
                crate::model_scope::resident_model_scope(&inputs, query.workspace, query.directory)
                    .await
            }
            _ => Ok(None),
        };
        match resolved {
            Ok(Some(scope)) => {
                return codeagent_plugin_model_selection::with_launcher_project(
                    scope,
                    next.run(request),
                )
                .await;
            }
            Ok(None) => {}
            Err(error) => return ModelHttpError::from(error).into_response(),
        }
    }
    next.run(request).await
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
            .map_err(IntoResponse::into_response)
    }
}

async fn authorize_catalog_query(
    state: &ServerState,
    headers: HeaderMap,
    query: Result<Query<ModelCatalogQuery>, QueryRejection>,
    is_v2: bool,
) -> Result<AuthorizedModelCatalogQuery, ModelHttpError> {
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
        let native_resident = desktop_identity.as_ref().is_some_and(|identity| {
            authorization_state.is_native_resident_client(identity, &headers)
        });
        let launcher = desktop_identity
            .as_ref()
            .or(catalog_identity.as_ref().ok())
            .is_some_and(|identity| matches!(identity, RequestIdentity::Launcher));
        let owner = desktop_identity
            .as_ref()
            .or(catalog_identity.as_ref().ok())
            .and_then(|identity| identity.session_owner().map(str::to_owned));
        Ok((catalog_identity, native_resident, launcher, owner, query))
    })
    .await;
    let (catalog_identity, native_resident, launcher, owner, query) = match authorized {
        Ok(Ok(authorized)) => authorized,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(ModelHttpError::Unavailable),
    };
    let authorization = resolve_catalog_scope(
        state.into(),
        CatalogCaller {
            owner: owner.as_deref(),
            launcher,
            native_resident,
        },
        &query,
        is_v2,
    )
    .await?;
    if catalog_identity.is_err() && !authorization.desktop_read {
        return Err(ModelHttpError::MissingCatalogScope);
    }
    Ok(AuthorizedModelCatalogQuery {
        scope: authorization.scope,
        refresh: is_v2 && query.refresh,
    })
}

pub(crate) async fn resolve_catalog_scope(
    inputs: crate::model_scope::ModelScopeInputs,
    caller: CatalogCaller<'_>,
    query: &ModelCatalogQuery,
    is_v2: bool,
) -> Result<CatalogAuthorization, ModelHttpError> {
    let owner = caller.owner.map(str::to_owned);
    let query = query.clone();
    let desktop =
        is_v2 && ((inputs.has_launcher_token && caller.launcher) || caller.native_resident);
    let resolution_inputs = inputs.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        if desktop
            && query.workspace.is_none()
            && let Some(directory) = query.directory.as_deref()
            && let Some(bin) = resolution_inputs.desktop_install_bin.as_deref()
            && let Some(canonical) = bin.to_str()
            && FsPath::new(directory).is_absolute()
            && FsPath::new(directory)
                .canonicalize()
                .is_ok_and(|path| path == bin)
        {
            let scope = authorize_desktop_catalog_scope(
                &resolution_inputs,
                owner.as_deref(),
                directory,
                canonical,
            )?;
            return Ok((CatalogScopeResolution::Resolved(scope), true));
        }
        if is_v2
            && caller.native_resident
            && owner.as_deref() == Some("local-user")
            && resident_selector(query.workspace.as_deref())
        {
            return Ok((
                CatalogScopeResolution::Resident {
                    workspace: query.workspace,
                    directory: query.directory,
                },
                true,
            ));
        }
        let launcher = is_v2 && resolution_inputs.has_launcher_token && caller.launcher;
        let scope = if launcher
            && query.workspace.is_none()
            && let Some(directory) = query.directory.as_deref()
        {
            launcher_catalog_scope(&resolution_inputs, directory)
        } else if launcher && query.workspace.is_some() {
            crate::model_scope::transcript_routes(
                &resolution_inputs,
                None,
                query.workspace.as_deref(),
                query.directory.as_deref(),
            )
        } else {
            authorize_model_scope(
                &resolution_inputs,
                owner.as_deref(),
                query.workspace.as_deref(),
                query.directory.as_deref(),
            )
            .map(CatalogScopeResolution::Resolved)
        }?;
        Ok((scope, false))
    })
    .await;
    let (resolution, desktop_read) = match resolved {
        Ok(Ok(resolved)) => resolved,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(ModelHttpError::Unavailable),
    };
    let scope = resolution.resolve(&inputs).await?;
    Ok(CatalogAuthorization {
        scope,
        desktop_default: desktop,
        desktop_read,
    })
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

#[derive(Debug)]
pub(crate) enum ModelHttpError {
    Unauthorized,
    MissingCatalogScope,
    InvalidSelector,
    WorkspaceNotFound,
    Unavailable,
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

/// Resolve the project model settings for a transcript-backed session.
pub(crate) fn transcript_model_routes(
    inputs: &crate::model_scope::ModelScopeInputs,
    session_id: &SessionId,
    owner: Option<&str>,
) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
    let configured = match crate::model_scope::project_settings_service(inputs.context.clone())? {
        Some(service) => service
            .call(|models, _| models.has_project_settings_loader())
            .map_err(|_| ModelSelectionError::Unavailable)?,
        None => false,
    };
    if !configured {
        return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
    }
    let context = inputs
        .context
        .as_ref()
        .ok_or(ModelSelectionError::Unavailable)?;
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| ModelSelectionError::Unavailable)?;
    let Some(location) = handle.block_on(session_location(context, session_id))? else {
        // Offline transcript sessions are still readable after restart.
        return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
    };
    let workspace = location.id;
    let root = location.cwd.filter(|_| workspace.is_none());
    if owner == Some("local-user") && resident_selector(workspace.as_ref().map(|id| id.as_str())) {
        // Even a previously loaded project must still be trusted at dispatch.
        let directory = root
            .as_deref()
            .filter(|path| path.is_absolute())
            .and_then(FsPath::to_str);
        return handle
            .block_on(crate::model_scope::resident_model_scope(
                inputs,
                workspace.map(|id| id.as_str().to_owned()),
                directory.map(str::to_owned),
            ))
            .map_err(|_| ModelSelectionError::Unavailable);
    }
    let routes = crate::model_scope::transcript_routes(
        inputs,
        owner,
        workspace.as_ref().map(|id| id.as_str()),
        root.as_deref().and_then(FsPath::to_str),
    )
    .map_err(|_| ModelSelectionError::Unavailable)?;
    // The plugin runs this synchronous resolver on a blocking worker.
    handle
        .block_on(routes.resolve(inputs))
        .map_err(|_| ModelSelectionError::Unavailable)
}

/// A normal /cd migrates the session. A temporary worktree changes only the
/// execution directory, and an explicit workspace always takes precedence.
pub(crate) async fn session_location(
    context: &cordis_rs::Context,
    session_id: &SessionId,
) -> Result<Option<context_management_contracts::session::SessionDirectory>, ModelSelectionError> {
    use model_access_contracts::ModelSelectionError::Unavailable;
    let location = context
        .get::<SessionService>()
        .map_err(|_| Unavailable)?
        .call(|service, _| service.api.get_workspace(session_id))
        .map_err(|_| Unavailable)?;
    let mut location = match location {
        Ok(location) => location,
        Err(SessionError::NotFound) => return Ok(None),
        Err(_) => return Err(Unavailable),
    };
    if location.id.is_none() {
        let worktrees = match context.get::<SessionWorktreeService>() {
            Ok(service) => service,
            Err(cordis_rs::ServiceLookupError::Missing { .. }) => return Ok(Some(location)),
            Err(_) => return Err(Unavailable),
        };
        if let Some(tree) = worktrees
            .call_async(|service, _| async move { service.api.active_worktree(session_id).await })
            .await
            .map_err(|_| Unavailable)?
            .map_err(|_| Unavailable)?
        {
            location.cwd = Some(tree.original_cwd);
        }
    }
    Ok(Some(location))
}
