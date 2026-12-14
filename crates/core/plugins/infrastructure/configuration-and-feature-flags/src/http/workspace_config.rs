//! Project settings are written only under a root authorized by the host.

use super::global_config::{
    authorize, invalid_request, project_config, read_config_patch, settings_error, unavailable,
};
use crate::{UserGlobalSettings, settings::WorkspaceBinding};
use agent_plugin_http::{ApiError, DeclaredRoute, HttpRegistrar, Method, RequestDirectory};
use axum::{
    Json,
    extract::{FromRequestParts, Query, Request},
    http::header,
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::http_server::{NativeResidentClient, RequestPrincipal};
use core_wire::requests::config::ConfigUpdateQuery;
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

const fn route(path: &'static str) -> DeclaredRoute {
    DeclaredRoute {
        method: Method::PATCH,
        path,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "workspace settings service is unavailable",
    }
}

pub(super) const PATCH_V1: DeclaredRoute = route("/api/v1/config");
pub(super) const PATCH_V2: DeclaredRoute = route("/api/v2/config");

/// The host must check both selectors against the principal. Unknown, inaccessible
/// and ambiguous workspaces intentionally have the same public response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceConfigScopeError {
    InvalidSelector,
    NotFound,
    Unavailable,
}

type ResolveWorkspace = dyn Fn(&RequestPrincipal, Option<&str>, Option<&str>) -> Result<PathBuf, WorkspaceConfigScopeError>
    + Send
    + Sync;

/// Resolves (principal, workspace id, directory) to the authorized project root.
#[derive(Clone)]
pub struct WorkspaceConfigResolver(pub Arc<ResolveWorkspace>);

pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    settings: Arc<UserGlobalSettings>,
    resolver: Option<WorkspaceConfigResolver>,
) -> io::Result<()> {
    for route in [PATCH_V1, PATCH_V2] {
        let settings = settings.clone();
        let resolver = resolver.clone();
        registrar.register(ctx, Method::PATCH, route.path, move |request: Request| {
            patch(settings.clone(), resolver.clone(), request)
        })?;
    }
    Ok(())
}

async fn patch(
    settings: Arc<UserGlobalSettings>,
    resolver: Option<WorkspaceConfigResolver>,
    request: Request,
) -> Result<Response, Response> {
    let (mut parts, body) = request.into_parts();
    let principal = authorize(
        parts.extensions.get::<RequestPrincipal>().cloned(),
        parts.extensions.get::<NativeResidentClient>().is_some(),
    )?;
    let Query(mut query) =
        Query::<ConfigUpdateQuery>::try_from_uri(&parts.uri).map_err(|_| invalid_request())?;
    if query.workspace.is_none() && query.directory.is_none() {
        let directory = RequestDirectory::from_request_parts(&mut parts, &())
            .await
            .map_err(|_| invalid_request())?;
        query.directory = Some(
            directory
                .as_path()
                .to_str()
                .ok_or_else(invalid_request)?
                .to_owned(),
        );
    }
    let patch = read_config_patch(&parts.headers, body).await?;
    // Personal model preferences cannot be persisted as project settings.
    if patch.contains_key("model") || patch.contains_key("provider") {
        return Err(invalid_request());
    }
    let resolver = resolver.ok_or_else(unavailable)?;
    let binding = tokio::task::spawn_blocking(move || resolve(&resolver, &principal, query))
        .await
        .unwrap_or(Err(WorkspaceConfigScopeError::Unavailable))
        .map_err(scope_error)?;
    let view = settings
        .patch_project(binding, patch)
        .await
        .map_err(settings_error)?;
    let config = project_config(serde_json::to_value(view).map_err(|_| unavailable())?)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(config)).into_response())
}

fn resolve(
    resolver: &WorkspaceConfigResolver,
    principal: &RequestPrincipal,
    query: ConfigUpdateQuery,
) -> Result<WorkspaceBinding, WorkspaceConfigScopeError> {
    use WorkspaceConfigScopeError::{InvalidSelector, NotFound};

    let workspace = query.workspace.as_deref();
    let directory = query.directory.as_deref();
    for value in [workspace, directory].into_iter().flatten() {
        if value.len() > 4096
            || value.trim().is_empty()
            || value.chars().any(char::is_control)
            || value.contains(char::REPLACEMENT_CHARACTER)
        {
            return Err(InvalidSelector);
        }
    }
    if directory.is_some_and(|path| !valid_directory(Path::new(path))) {
        return Err(InvalidSelector);
    }
    let root = (resolver.0)(principal, workspace, directory)?;
    if !valid_directory(&root) {
        return Err(NotFound);
    }
    let root = root.canonicalize().map_err(|_| NotFound)?;
    if !root.is_dir()
        || directory.is_some_and(|path| Path::new(path).canonicalize().ok().as_ref() != Some(&root))
    {
        return Err(NotFound);
    }
    Ok(WorkspaceBinding {
        directory: root.clone(),
        root,
        enabled_sources: None,
        flag_document: None,
    })
}

fn valid_directory(path: &Path) -> bool {
    // Match the host's directory boundary even for an explicit query that bypasses
    // RequestDirectory. Never resolve a network share or a device namespace here.
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) {
            return false;
        }
    }
    path.is_absolute()
        && !path
            .to_string_lossy()
            .split(['/', '\\'])
            .any(|part| part == "..")
}

fn scope_error(error: WorkspaceConfigScopeError) -> Response {
    match error {
        WorkspaceConfigScopeError::InvalidSelector => invalid_request(),
        WorkspaceConfigScopeError::NotFound => {
            ApiError::not_found("config.not_found", "Workspace not found").into_response()
        }
        WorkspaceConfigScopeError::Unavailable => unavailable(),
    }
}
