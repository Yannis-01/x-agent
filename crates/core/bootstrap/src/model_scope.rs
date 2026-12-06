//! Resolves trusted model workspace scope for HTTP, session admission and dispatch.

use crate::ServerState;
use agent_runtime_contracts::TurnAdmissionScope;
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
    load_workspace_settings(state, &scope, &root).map_err(|_| ModelScopeError::Unavailable)?;
    Ok(Some(scope))
}

pub(crate) fn resolve_model_workspace(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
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
    let scope = store
        .model_workspace_scope(admission_scope(owner), workspace, directory)
        .map_err(|_| ModelScopeError::Unavailable)?
        .ok_or(ModelScopeError::WorkspaceNotFound)?;
    Ok(Some(scope))
}

pub(crate) fn load_session_model_scope(
    state: &ServerState,
    session_id: &str,
    identity: TurnAdmissionScope<'_>,
) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
    let owner = match identity {
        TurnAdmissionScope::Owner(owner) => owner,
        TurnAdmissionScope::Launcher => return Ok(None),
    };
    let Some(sessions) = state.session_service() else {
        return Ok(None);
    };
    let cwd = sessions
        .api
        .get_cwd(&core_contracts::SessionId::from(session_id.to_owned()))
        .map_err(|_| ModelSelectionError::SessionNotFound)?;
    let root = cwd
        .to_str()
        .ok_or(ModelSelectionError::Unavailable)?
        .to_owned();
    let scope = ModelRouteScope::new(owner.to_owned(), None);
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
