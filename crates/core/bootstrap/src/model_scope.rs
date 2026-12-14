//! Resolves trusted model workspace scope for HTTP, session admission and dispatch.

use crate::ServerState;
use codeagent_plugin_model_custom::CustomModels;
use cordis_rs::{Context, ServiceLookupError, ServiceRef};
use std::io;
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionDirectoryLookup;
use codeagent_plugin_session_management::storage::{ModelWorkspaceMatch, SqliteStore};
use codeagent_plugin_workspace_management::WorkspaceService;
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
    let service = project_settings_service(state.lifecycle_context())
        .map_err(|_| ModelScopeError::Unavailable)?;
    project_settings_loader(service)(&scope, root).map_err(|_| ModelScopeError::Unavailable)?;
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

pub(crate) fn project_settings_service(
    context: Option<Context>,
) -> Result<Option<ServiceRef<CustomModels>>, ModelSelectionError> {
    match context.map(|context| context.get::<CustomModels>()) {
        None | Some(Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. })) => Ok(None),
        Some(Ok(service)) => Ok(Some(service)),
        Some(Err(_)) => Err(ModelSelectionError::Unavailable),
    }
}

type ModelSettingsLoader<'a> = dyn Fn(&ModelRouteScope, &str) -> io::Result<()> + 'a;

pub(crate) fn project_settings_loader(
    service: Option<ServiceRef<CustomModels>>,
) -> impl Fn(&ModelRouteScope, &str) -> io::Result<()> {
    move |scope, root| match &service {
        Some(service) => service
            .call(|models, _| models.ensure_project_settings(scope, root))
            .map_err(io::Error::other)?,
        None => Ok(()),
    }
}

pub(crate) fn load_session_model_scope(
    state: &ServerState,
    session_id: &str,
    identity: TurnAdmissionScope<'_>,
) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
    let load = project_settings_loader(project_settings_service(state.lifecycle_context())?);
    load_session_scope(
        state.storage.as_ref(),
        Some(&load),
        session_id,
        identity,
    )
}

pub(crate) fn load_session_scope(
    store: Option<&SqliteStore>,
    loader: Option<&ModelSettingsLoader<'_>>,
    session_id: &str,
    identity: TurnAdmissionScope<'_>,
) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
    let Some(store) = store else {
        return Ok(None);
    };
    let (scope, root) = store
        .model_session_scope(session_id, identity)
        .map_err(|_| ModelSelectionError::Unavailable)?
        .ok_or(ModelSelectionError::SessionNotFound)?;
    load_workspace_settings(loader, &scope, &root)?;
    Ok(Some(scope))
}

fn load_workspace_settings(
    loader: Option<&ModelSettingsLoader<'_>>,
    scope: &ModelRouteScope,
    stored_root: &str,
) -> Result<(), ModelSelectionError> {
    let Some(load) = loader else {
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
