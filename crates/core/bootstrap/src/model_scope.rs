//! Resolves trusted model workspace scope for HTTP, session admission and dispatch.

use crate::ServerState;
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_session_management::storage::ModelWorkspaceMatch;
use core_contracts::ModelRouteScope;
use model_access_contracts::ModelSelectionError;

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
    let Some((scope, root)) = resolve_model_workspace(state, owner, workspace, directory)? else {
        return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
    };
    load_catalog_workspace(state, scope, &root)
}

pub(crate) fn authorize_launcher_session_catalog_scope(
    state: &ServerState,
    directory: &str,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    if let Some((scope, root)) = resolve_workspace(state, None, None, Some(directory), None)? {
        return load_catalog_workspace(state, scope, &root);
    }
    require_open_session_directory(state, directory)?;
    Ok(None)
}

fn load_catalog_workspace(
    state: &ServerState,
    scope: ModelRouteScope,
    root: &str,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    load_workspace_settings(state, &scope, root).map_err(|_| ModelScopeError::Unavailable)?;
    Ok(Some(scope))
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

fn require_open_session_directory(
    state: &ServerState,
    directory: &str,
) -> Result<(), ModelScopeError> {
    let path = std::path::Path::new(directory);
    if !path.is_absolute() {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    let canonical_directory = path
        .canonicalize()
        .ok()
        .filter(|path| path.is_dir())
        .ok_or(ModelScopeError::WorkspaceNotFound)?;
    let sessions = state
        .session_directories
        .as_ref()
        .ok_or(ModelScopeError::WorkspaceNotFound)?;
    let matches = sessions
        .call(|sessions, _| sessions.contains(&canonical_directory))
        .map_err(|_| ModelScopeError::Unavailable)?
        .map_err(|_| ModelScopeError::Unavailable)?;
    if !matches {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    Ok(())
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
    // Legacy sessions live in a synthetic deployment workspace.
    if stored_root == "." && scope.workspace_id.as_deref() == Some("workspace-local") {
        return Ok(());
    }
    let root = std::path::Path::new(stored_root);
    if !root.is_absolute() {
        return Err(ModelSelectionError::Unavailable);
    }
    let root = root
        .canonicalize()
        .map_err(|_| ModelSelectionError::Unavailable)?;
    if !root.is_dir() {
        return Err(ModelSelectionError::Unavailable);
    }
    load(scope, &root).map_err(|_| ModelSelectionError::Unavailable)?;
    Ok(())
}

fn valid_selector(value: &str) -> bool {
    value.len() <= 4096 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

pub(crate) fn admission_scope(owner: Option<&str>) -> TurnAdmissionScope<'_> {
    owner.map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner)
}
