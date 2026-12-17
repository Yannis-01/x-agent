//! Resolves trusted model workspace scope for HTTP, session admission and dispatch.

use crate::ServerState;
use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_configuration_and_feature_flags::{
    WorkspaceConfigResolver, WorkspaceConfigScopeError,
};
use codeagent_plugin_model_custom::CustomModels;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionDirectoryLookup;
use codeagent_plugin_session_management::storage::{ModelWorkspaceMatch, SqliteStore};
use codeagent_plugin_workspace_management::{WorkspaceError, WorkspaceId, WorkspaceService};
use cordis_rs::{Context, ServiceLookupError, ServiceRef};
use core_contracts::ModelRouteScope;
use core_wire::responses::workspace::Workspace;
use model_access_contracts::ModelSelectionError;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) enum ModelScopeError {
    InvalidSelector,
    WorkspaceNotFound,
    Unavailable,
}

/// Storage and Settings view used by the model provider HTTP adapter.
#[derive(Clone)]
pub(crate) struct ModelScopeInputs {
    pub(crate) storage: Option<SqliteStore>,
    pub(crate) context: Option<Context>,
    pub(crate) has_launcher_token: bool,
    pub(crate) desktop_install_bin: Option<PathBuf>,
}

impl From<&ServerState> for ModelScopeInputs {
    fn from(state: &ServerState) -> Self {
        Self {
            storage: state.storage.clone(),
            context: state.lifecycle_context(),
            has_launcher_token: state.auth_token.is_some(),
            desktop_install_bin: state.desktop_install_bin.clone(),
        }
    }
}

pub(crate) fn authorize_model_catalog_scope(
    state: &ServerState,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    authorize_model_scope(&state.into(), owner, workspace, directory)
}

pub(crate) fn authorize_model_scope(
    inputs: &ModelScopeInputs,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let resolved = if !inputs.has_launcher_token && owner.is_none() && workspace.is_none() {
        resolve_workspace(inputs.storage.as_ref(), owner, workspace, directory, None)?
    } else {
        resolve_model_workspace(inputs.storage.as_ref(), owner, workspace, directory)?
    };
    let Some((scope, root)) = resolved else {
        return Ok(owner.map(|owner| ModelRouteScope::new(owner, None)));
    };
    load_catalog_workspace(inputs.context.clone(), scope, &root)
}

/// Launcher resolution is separate from native resident reads, which must
/// additionally check trust and ownership before using local registrations.
#[derive(Clone)]
pub(crate) struct LauncherProjects {
    store: SqliteStore,
    workspaces: ServiceRef<WorkspaceService>,
    custom: ServiceRef<CustomModels>,
}

impl LauncherProjects {
    pub(crate) fn from_inputs(inputs: &ModelScopeInputs) -> Option<Self> {
        let context = inputs.context.as_ref()?;
        let custom = context.get::<CustomModels>().ok()?;
        if !custom
            .call(|models, _| models.has_project_settings_loader())
            .ok()?
        {
            return None;
        }
        Some(Self {
            store: inputs.storage.clone()?,
            workspaces: context.get::<WorkspaceService>().ok()?,
            custom,
        })
    }

    /// Match the same durable workspace as the catalog and session route lookup.
    /// Never interpret an ambiguous match as permission to read a local file.
    pub(crate) async fn for_creation(
        &self,
        workspace: Option<String>,
        directory: Option<String>,
    ) -> Result<Option<ModelRouteScope>, ModelScopeError> {
        if directory
            .as_deref()
            .is_some_and(|path| !Path::new(path).is_absolute())
        {
            return Ok(None);
        }
        let store = self.store.clone();
        let load = project_settings_loader(Some(self.custom.clone()));
        let id = workspace.clone();
        let path = directory.clone();
        let durable = tokio::task::spawn_blocking(move || -> Result<_, ModelScopeError> {
            let found =
                resolve_workspace(Some(&store), None, id.as_deref(), path.as_deref(), None)?;
            if let Some((scope, root)) = found {
                load(&scope, &root).map_err(|_| ModelScopeError::Unavailable)?;
                return Ok(Some(scope));
            }
            Ok(None)
        })
        .await
        .map_err(|_| ModelScopeError::Unavailable)??;
        if durable.is_some() {
            return Ok(durable);
        }
        self.resolve(workspace, directory).await
    }

    pub(crate) async fn resolve(
        &self,
        workspace: Option<String>,
        directory: Option<String>,
    ) -> Result<Option<ModelRouteScope>, ModelScopeError> {
        let record = registered_workspace(&self.workspaces, workspace, directory).await?;
        let Some(record) = record else {
            return Ok(None);
        };
        let load = project_settings_loader(Some(self.custom.clone()));
        tokio::task::spawn_blocking(move || {
            let scope = ModelRouteScope::new("local-user", Some(record.id));
            load(&scope, &record.cwd).map_err(|_| ModelScopeError::Unavailable)?;
            Ok(Some(scope))
        })
        .await
        .map_err(|_| ModelScopeError::Unavailable)?
    }
}

/// The workspace service owns registration and path normalization. A supplied
/// id must agree with the directory, even when that directory is unregistered.
async fn registered_workspace(
    workspaces: &ServiceRef<WorkspaceService>,
    workspace: Option<String>,
    directory: Option<String>,
) -> Result<Option<Workspace>, ModelScopeError> {
    if workspace.as_deref().is_some_and(|id| !valid_selector(id))
        || directory.as_deref().is_some_and(|path| {
            !valid_selector(path)
                || !Path::new(path).is_absolute()
                || path.split(['/', '\\']).any(|part| part == "..")
        })
    {
        return Err(ModelScopeError::InvalidSelector);
    }
    let expected = workspace.clone();
    let record = workspaces
        .call_async(move |service, _| async move {
            match (workspace, directory) {
                (_, Some(path)) => service.get_workspace_by_path(path).await,
                (Some(id), None) => service.get_workspace(&id).await.map(Some),
                (None, None) => Ok(None),
            }
        })
        .await
        .map_err(|_| ModelScopeError::Unavailable)?
        .map_err(|error| match error {
            WorkspaceError::NotFound | WorkspaceError::InvalidId => {
                ModelScopeError::WorkspaceNotFound
            }
            _ => ModelScopeError::Unavailable,
        })?;
    if expected.is_some() && record.as_ref().map(|w| &w.id) != expected.as_ref() {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    Ok(record)
}

pub(crate) enum CatalogScopeResolution {
    Resident {
        workspace: Option<String>,
        directory: Option<String>,
    },
    LauncherProject {
        projects: LauncherProjects,
        workspace: Option<String>,
        directory: Option<String>,
        allow_global: bool,
    },
    Resolved(Option<ModelRouteScope>),
    RegisteredLauncherDirectory(PathBuf),
}

impl CatalogScopeResolution {
    pub(crate) async fn resolve(
        self,
        inputs: &ModelScopeInputs,
    ) -> Result<Option<ModelRouteScope>, ModelScopeError> {
        match self {
            Self::Resolved(scope) => Ok(scope),
            Self::Resident {
                workspace,
                directory,
            } => resident_model_scope(inputs, workspace, directory).await,
            Self::LauncherProject {
                projects,
                workspace,
                directory,
                allow_global,
            } => {
                let project = projects.resolve(workspace, directory).await?;
                if project.is_none() && !allow_global {
                    return Err(ModelScopeError::WorkspaceNotFound);
                }
                Ok(project)
            }
            Self::RegisteredLauncherDirectory(directory) => {
                let workspaces = inputs
                    .context
                    .as_ref()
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

/// Legacy storage IDs outside WorkspaceService's namespace keep their existing
/// owner-scoped lookup and do not qualify for native catalog access by ID.
pub(crate) fn resident_selector(workspace: Option<&str>) -> bool {
    workspace.is_none_or(|id| WorkspaceId::parse(id).is_some())
}

/// For the authenticated local resident, a trusted registration adds project
/// models to the owner's catalog. Absence of a project never means unscoped access.
pub(crate) async fn resident_model_scope(
    inputs: &ModelScopeInputs,
    workspace: Option<String>,
    directory: Option<String>,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let user = ModelRouteScope::new("local-user", None);
    if workspace.is_none() && directory.is_none() {
        return Ok(Some(user));
    }
    let workspaces = inputs
        .context
        .as_ref()
        .ok_or(ModelScopeError::Unavailable)?
        .get::<WorkspaceService>()
        .map_err(|_| ModelScopeError::Unavailable)?;
    let record = registered_workspace(&workspaces, workspace, directory.clone()).await?;
    let trusted = match &record {
        Some(project) => workspaces
            .call_async(|service, _| async move { service.is_trusted(&project.cwd).await })
            .await
            .map_err(|_| ModelScopeError::Unavailable)?
            .map_err(|_| ModelScopeError::Unavailable)?,
        None => false,
    };
    let inputs = inputs.clone();
    tokio::task::spawn_blocking(move || {
        let (id, root) = match (record, directory.as_deref()) {
            (Some(project), _) => (Some(project.id), project.cwd),
            (None, Some(path)) => (
                None,
                canonical_launcher_directory(path)?
                    .to_string_lossy()
                    .into_owned(),
            ),
            (None, None) => return Err(ModelScopeError::WorkspaceNotFound),
        };
        let scope = ModelRouteScope::new(&user.owner_id, id);
        // Check both spellings independently. An exact match in the durable
        // store would otherwise hide a conflicting canonical path.
        let selectors = scope
            .workspace_id
            .as_deref()
            .map(|id| (Some(id), None))
            .into_iter()
            .chain([(None, Some(root.as_str()))])
            .chain(
                directory
                    .as_deref()
                    .filter(|path| *path != root.as_str())
                    .map(|path| (None, Some(path))),
            );
        for (id, path) in selectors {
            if let Some((stored, stored_root)) =
                resolve_workspace(inputs.storage.as_ref(), None, id, path, None)?
                && (stored.owner_id != user.owner_id
                    || (scope.workspace_id.is_some() && (stored != scope || stored_root != root)))
            {
                return Err(ModelScopeError::WorkspaceNotFound);
            }
        }
        if !trusted {
            return Ok(Some(user));
        }
        load_catalog_workspace(inputs.context, scope, &root)
    })
    .await
    .map_err(|_| ModelScopeError::Unavailable)?
}

pub(crate) fn launcher_catalog_scope(
    inputs: &ModelScopeInputs,
    directory: &str,
) -> Result<CatalogScopeResolution, ModelScopeError> {
    if let Some((scope, root)) =
        resolve_workspace(inputs.storage.as_ref(), None, None, Some(directory), None)?
    {
        return load_catalog_workspace(inputs.context.clone(), scope, &root)
            .map(CatalogScopeResolution::Resolved);
    }
    let directory = canonical_launcher_directory(directory)?;
    let allow_global = match inputs
        .context
        .as_ref()
        .filter(|_| inputs.desktop_install_bin.is_some())
        .and_then(|context| context.get::<SessionDirectoryLookup>().ok())
    {
        Some(sessions) => sessions
            .call(|sessions, _| sessions.contains(&directory))
            .map_err(|_| ModelScopeError::Unavailable)?
            .map_err(|_| ModelScopeError::Unavailable)?,
        None => inputs.desktop_install_bin.is_none(),
    };
    if let Some(projects) = LauncherProjects::from_inputs(inputs) {
        return Ok(CatalogScopeResolution::LauncherProject {
            projects,
            workspace: None,
            directory: Some(directory.to_string_lossy().into_owned()),
            allow_global,
        });
    }
    if allow_global {
        return Ok(CatalogScopeResolution::Resolved(None));
    }
    // Static catalogs still use workspace registration only for authorization.
    Ok(CatalogScopeResolution::RegisteredLauncherDirectory(
        directory,
    ))
}

fn load_catalog_workspace(
    context: Option<Context>,
    scope: ModelRouteScope,
    root: &str,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let service = project_settings_service(context).map_err(|_| ModelScopeError::Unavailable)?;
    project_settings_loader(service)(&scope, root).map_err(|_| ModelScopeError::Unavailable)?;
    Ok(Some(scope))
}

/// Device requests must stay within the owner-aware store. Local registration
/// is a fallback only for the launcher, never for an ambiguous match.
pub(crate) fn transcript_routes(
    inputs: &ModelScopeInputs,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<CatalogScopeResolution, ModelScopeError> {
    if let Some((scope, root)) =
        resolve_workspace(inputs.storage.as_ref(), owner, workspace, directory, None)?
    {
        return load_catalog_workspace(inputs.context.clone(), scope, &root)
            .map(CatalogScopeResolution::Resolved);
    }
    if owner.is_none()
        && (workspace.is_some() || directory.is_some())
        && let Some(projects) = LauncherProjects::from_inputs(inputs)
    {
        return Ok(CatalogScopeResolution::LauncherProject {
            projects,
            workspace: workspace.map(str::to_owned),
            directory: directory.map(str::to_owned),
            allow_global: workspace.is_none(),
        });
    }
    if workspace.is_some() {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    Ok(CatalogScopeResolution::Resolved(
        owner.map(|owner| ModelRouteScope::new(owner, None)),
    ))
}

pub(crate) fn resolve_model_workspace(
    storage: Option<&SqliteStore>,
    owner: Option<&str>,
    workspace: Option<&str>,
    directory: Option<&str>,
) -> Result<Option<(ModelRouteScope, String)>, ModelScopeError> {
    let resolved = resolve_workspace(storage, owner, workspace, directory, None)?;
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
    inputs: &ModelScopeInputs,
    owner: Option<&str>,
    directory: &str,
    desktop_directory: &str,
) -> Result<Option<ModelRouteScope>, ModelScopeError> {
    let resolved = resolve_workspace(
        inputs.storage.as_ref(),
        owner,
        None,
        Some(directory),
        Some(desktop_directory),
    )?;
    if let Some((scope, root)) = resolved {
        return load_catalog_workspace(inputs.context.clone(), scope, &root);
    }
    // The desktop fallback applies only when the directory is unregistered for every owner.
    if owner.is_some()
        && resolve_workspace(
            inputs.storage.as_ref(),
            None,
            None,
            Some(directory),
            Some(desktop_directory),
        )?
        .is_some()
    {
        return Err(ModelScopeError::WorkspaceNotFound);
    }
    Ok(owner.map(|owner| ModelRouteScope::new(owner, None)))
}

fn resolve_workspace(
    storage: Option<&SqliteStore>,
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
    let store = storage.ok_or(ModelScopeError::Unavailable)?;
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
        None
        | Some(Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. })) => {
            Ok(None)
        }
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
    load_session_scope(state.storage.as_ref(), Some(&load), session_id, identity)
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

/// Resolve only a workspace identity already obtained from the session binding.
/// An ambiguous durable registration must never fall back to a local path.
pub(crate) async fn selection_workspace(
    inputs: Option<std::sync::Arc<ModelScopeInputs>>,
    scope: Option<ModelRouteScope>,
) -> Option<(ModelRouteScope, String)> {
    let inputs = inputs?;
    let scope = scope?;
    let id = scope.workspace_id.clone()?;
    let storage = inputs.storage.clone();
    let lookup = scope.clone();
    let durable = tokio::task::spawn_blocking(move || {
        resolve_workspace(
            storage.as_ref(),
            Some(&lookup.owner_id),
            lookup.workspace_id.as_deref(),
            None,
            None,
        )
    })
    .await
    .ok()?
    .ok()?;
    if let Some((registered, root)) = durable {
        return (registered == scope).then_some((registered, root));
    }
    if scope.owner_id != "local-user" {
        return None;
    }
    let projects = LauncherProjects::from_inputs(&inputs)?;
    let record = registered_workspace(&projects.workspaces, Some(id), None)
        .await
        .ok()??;
    Some((scope, record.cwd))
}

#[cfg(test)]
#[path = "../tests/unit/model_scope/tests.rs"]
mod tests;
