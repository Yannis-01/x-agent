//! Resolves trusted model workspace scope for HTTP, session admission and dispatch.

use crate::ServerState;
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_configuration_and_feature_flags::{
    WorkspaceConfigResolver, WorkspaceConfigScopeError,
};
use codeagent_plugin_session_management::plugin::codeagent::session::SessionDirectoryLookup;
use codeagent_plugin_session_management::storage::ModelWorkspaceMatch;
use codeagent_plugin_workspace_management::{WorkspaceId, WorkspaceService};
use core_contracts::ModelRouteScope;
use model_access_contracts::ModelSelectionError;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) enum ModelScopeError {
    InvalidSelector,
    WorkspaceNotFound,
    Unavailable,
}

pub(crate) fn authorize_model_catalog_scope(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let resolved = if state.auth_token.is_none() && owner.is_none() && workspace.is_none() {
        resolve_workspace(state, owner, workspace, directory, None)?
    } else {
        resolve_model_workspace(state, owner, workspace, directory)?
    };
    let Some((scope, root)) = resolved else {
        return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
    };
    load_catalog_workspace(state, scope, &root)
}

pub(crate) enum CatalogScopeResolution {
    Resolved(Option<ModelRouteScope>),
    RegisteredLauncherDirectory(PathBuf),
}

impl CatalogScopeResolution {
    pub(crate) async fn resolve(
        self,
        state: &ServerState,
    ) -> Result<Option<ModelRouteScope>, ModelScopeError> {
        match self {
            Self::Resolved(scope) => Ok(scope),
            Self::RegisteredLauncherDirectory(directory) => {
                let workspaces = state
                    .lifecycle_context()
                    .ok_or(ModelScopeError::WorkspaceNotFound)?
                    .get::<WorkspaceService>()
                    .map_err(|_| ModelScopeError::WorkspaceNotFound)?;
                let workspace = workspaces
                    .call_async(|service, _| async move {
                        service.get_workspace_by_path(directory).await
                    })
                    .await
                    .map_err(|_| ModelScopeError::Unavailable)?
                    .map_err(|_| ModelScopeError::Unavailable)?;
                workspace.ok_or(ModelScopeError::WorkspaceNotFound)?;
                Ok(None)
            }
        }
    }
}

pub(crate) fn launcher_catalog_scope(
    state: &ServerState,
    directory: &str,
) -> Result<CatalogScopeResolution, ModelScopeError> {
    if let Some((scope, root)) = resolve_workspace(state, None, None, Some(directory), None)? {
        return load_catalog_workspace(state, scope, &root).map(CatalogScopeResolution::Resolved);
    }
    let directory = canonical_launcher_directory(directory)?;
    if state.desktop_install_bin.is_none() {
        return Ok(CatalogScopeResolution::Resolved(None));
    }
    if let Some(sessions) = state
        .lifecycle_context()
        .and_then(|context| context.get::<SessionDirectoryLookup>().ok())
        && sessions
            .call(|sessions, _| sessions.contains(&directory))
            .map_err(|_| ModelScopeError::Unavailable)?
            .map_err(|_| ModelScopeError::Unavailable)?
    {
        return Ok(CatalogScopeResolution::Resolved(None));
    }
    // 工作区登记可跨重启复用。目录仅授权读取部署目录，项目作用域仍由模型存储解析。
    Ok(CatalogScopeResolution::RegisteredLauncherDirectory(
        directory,
    ))
}

fn load_catalog_workspace(
    state: &ServerState,
    scope: ModelRouteScope,
    root: &str,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    load_workspace_settings(state, &scope, root).map_err(|_| ModelScopeError::Unavailable)?;
    Ok(Some(scope))
}

/// Resolve only the model store's trusted root. An ordinary unregistered
/// directory retains the caller's user routes.
pub(crate) fn transcript_routes(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let resolved = resolve_workspace(state, owner, workspace, directory, None)?;
    match resolved {
        Some((scope, root)) => load_catalog_workspace(state, scope, &root),
        None if workspace.is_some() => Err(ModelScopeError::WorkspaceNotFound),
        None => Ok(owner.map(|owner| ModelRouteScope::new(owner, None))),
    }
}

pub(crate) fn resolve_model_workspace(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<(ModelRouteScope, String)>, ModelScopeError> {
    let resolved = resolve_workspace(state, owner, workspace, directory, None)?;
    if resolved.is_none() && (workspace.is_some() || directory.is_some()) {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    Ok(resolved)
}

/// Devices use the owner-scoped session inventory. A launcher can also use an
/// explicit directory or a workspace registered via /workspaces before any session.
pub(crate) fn settings_workspace_resolver(
    store: codeagent_plugin_session_management::storage::SqliteStore,
    context: cordis_rs::Context,
) -> WorkspaceConfigResolver {
    use WorkspaceConfigScopeError as Error;
    use core_runtime_services::http_server::RequestPrincipal;
    WorkspaceConfigResolver(std::sync::Arc::new(
        move |principal, workspace, directory| {
            let scope = match principal {
                RequestPrincipal::Launcher if workspace.is_none() => {
                    return directory.map(PathBuf::from).ok_or(Error::InvalidSelector);
                }
                RequestPrincipal::Launcher => TurnAdmissionScope::Launcher,
                RequestPrincipal::Device { owner_id } => TurnAdmissionScope::Owner(owner_id),
            };
            // Resolve ids separately. The caller checks the canonical root against any
            // accompanying directory before binding it to the settings service.
            let path = directory.filter(|_| workspace.is_none());
            let canonical = path.and_then(|p| Path::new(p).canonicalize().ok());
            let stored = match store
                .model_workspace_scope(
                    scope,
                    workspace,
                    path,
                    canonical.as_deref().and_then(Path::to_str),
                )
                .map_err(|_| Error::Unavailable)?
            {
                ModelWorkspaceMatch::Unique(_, root) => Some(PathBuf::from(root)),
                ModelWorkspaceMatch::Missing => None,
                ModelWorkspaceMatch::Ambiguous => return Err(Error::NotFound),
            };
            if let (RequestPrincipal::Launcher, Some(id)) = (principal, workspace)
                && WorkspaceId::parse(id).is_some()
                && let Some(registered) = registered_settings_root(&context, id)?
            {
                // Both inventories allocate IDs independently. Never pick one of
                // two different projects based on lookup order.
                if let Some(root) = stored.as_ref()
                    && root.canonicalize().map_err(|_| Error::NotFound)?
                        != registered.canonicalize().map_err(|_| Error::NotFound)?
                {
                    return Err(Error::NotFound);
                }
                return Ok(registered);
            }
            stored.ok_or(Error::NotFound)
        },
    ))
}

fn registered_settings_root(
    context: &cordis_rs::Context,
    id: &str,
) -> Result<Option<PathBuf>, WorkspaceConfigScopeError> {
    use WorkspaceConfigScopeError::Unavailable;
    // Settings starts before the optional Workspace plugin. Resolve its current
    // generation per request, on the settings handler's spawn_blocking thread.
    let workspaces = match context.get::<WorkspaceService>() {
        Ok(workspaces) => workspaces,
        Err(cordis_rs::ServiceLookupError::Missing { .. }) => return Ok(None),
        Err(_) => return Err(Unavailable),
    };
    tokio::runtime::Handle::try_current()
        .map_err(|_| Unavailable)?
        .block_on(
            workspaces.call_async(|service, _| async move { service.get_workspace_path(id).await }),
        )
        .map_err(|_| Unavailable)?
        .map_err(|_| Unavailable)
}

fn canonical_launcher_directory(directory: &str) -> Result<PathBuf, ModelScopeError> {
    let path = Path::new(directory);
    if !path.is_absolute() {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    path.canonicalize()
        .ok()
        .filter(|path| path.is_dir())
        .ok_or(ModelScopeError::WorkspaceNotFound)
}

pub(crate) fn authorize_desktop_catalog_scope(
    state: &ServerState,
    owner: Option<&str>,
    directory: &str,
    desktop_directory: &str,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let resolved = resolve_workspace(state, owner, None, Some(directory), Some(desktop_directory))?;
    if let Some((scope, root)) = resolved {
        return load_catalog_workspace(state, scope, &root);
    }
    // The desktop fallback applies only when the directory is unregistered for every owner.
    if owner.is_some()
        && resolve_workspace(state, None, None, Some(directory), Some(desktop_directory))?.is_some()
    {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    Ok(owner.map(|owner| ModelRouteScope::new(owner, None)))
}

fn resolve_workspace(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
    desktop_directory: Option<&str>,
) -> Result<Option<(ModelRouteScope, String)>, ModelScopeError> {
    if workspace.is_none() && directory.is_none() {
        return Ok(None);
    }
    if workspace.is_some_and(|id| !valid_selector(id))
        || directory.is_some_and(|path| {
            !valid_selector(path) || path.split(['/', '\\']).any(|segment| segment == "..")
        })
    {
        return Err(ModelScopeError::InvalidSelector);
    }
    let store = state.storage.as_ref().ok_or(ModelScopeError::Unavailable)?;
    match store
        .model_workspace_scope(
            admission_scope(owner),
            workspace,
            directory,
            desktop_directory,
        )
        .map_err(|_| ModelScopeError::Unavailable)?
    {
        ModelWorkspaceMatch::Unique(scope, root) => Ok(Some((scope, root))),
        ModelWorkspaceMatch::Missing => Ok(None),
        ModelWorkspaceMatch::Ambiguous => Err(ModelScopeError::WorkspaceNotFound),
    }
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
    load(scope, stored_root).map_err(|_| ModelSelectionError::Unavailable)
}

fn valid_selector(value: &str) -> bool {
    value.len() <= 4096 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

pub(crate) fn admission_scope(owner: Option<&str>) -> TurnAdmissionScope<'_> {
    owner.map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner)
}

#[cfg(test)]
#[path = "../tests/unit/model_scope/tests.rs"]
mod tests;
