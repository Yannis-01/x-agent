use crate::{
    ChildSettingsFile, ServerState, WorkspaceSettingsInput,
    service::builtin_runtime::BuiltinRuntime,
};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths, WorkspaceBinding},
};
use codeagent_plugin_session_management::plugin::workspace_settings::{
    WorkspaceChanges, WorkspaceChangesPlugin,
};
use core_contracts::settings::*;
use core_services::base::{ConfigSchemaRegistry, SettingsProvider, SettingsWriter};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, OnceLock},
};

pub(crate) struct HostSettings {
    pub(super) engine: Arc<SettingsEngine>,
    pub(super) reader: Arc<SettingsProvider>,
    pub(super) writer: Arc<SettingsWriter>,
    cwd: PathBuf,
    changes: Arc<WorkspaceChanges>,
    startup: OnceLock<WorkspaceSettingsInput>,
    overrides: Mutex<HashMap<String, WorkspaceSettingsInput>>,
    global_workspace: OnceLock<WorkspaceHandle>,
    opened: Mutex<HashMap<WorkspaceHandle, String>>,
}

/// The serve runtime and offline schema export use declarations supplied by the same built-in owners.
pub fn builtin_settings_registrations() -> Vec<Registration> {
    vec![
        codeagent_plugin_model_access::settings::registration(),
        codeagent_plugin_sandbox_isolation::settings::registration(),
        codeagent_plugin_authorization_and_approval::settings::registration(),
        codeagent_plugin_extension_management::settings::registration(),
        codeagent_plugin_session_management::settings::registration(),
        codeagent_plugin_cli_integration::settings::registration(),
        codeagent_plugin_observability_service::settings::registration(),
    ]
}

impl HostSettings {
    pub(crate) async fn mount(runtime: &mut BuiltinRuntime) -> io::Result<Self> {
        let paths = SettingsPaths::from_env().map_err(io::Error::other)?;
        let engine = Arc::new(SettingsEngine::new(paths));
        let reader = runtime
            .mount_service::<_, SettingsProvider>(SettingsPlugin, engine.clone())
            .await?;
        let changes = runtime
            .mount_service::<_, WorkspaceChanges>(WorkspaceChangesPlugin, ())
            .await?;
        let registry = runtime
            .service::<ConfigSchemaRegistry>()
            .map_err(io::Error::other)?;
        let writer = runtime
            .service::<SettingsWriter>()
            .map_err(io::Error::other)?;
        for registration in builtin_settings_registrations() {
            registry
                .register_fields(registration)
                .map_err(io::Error::other)?;
        }
        Ok(Self {
            engine,
            reader,
            writer,
            changes,
            cwd: std::env::current_dir()?.canonicalize()?,
            startup: OnceLock::new(),
            overrides: Mutex::new(HashMap::new()),
            global_workspace: OnceLock::new(),
            opened: Mutex::new(HashMap::new()),
        })
    }

    fn normalize(
        &self,
        mut input: WorkspaceSettingsInput,
    ) -> Result<WorkspaceSettingsInput, SettingsError> {
        if let Some(lower) = input.inherited_document.take() {
            input.flag_document = Some(match input.flag_document.take() {
                Some(higher) => self.engine.merge_flag_inputs(&lower, &higher)?,
                None => lower,
            });
        }
        Ok(input)
    }

    pub(crate) fn configure(&self, input: WorkspaceSettingsInput) -> io::Result<()> {
        self.startup
            .set(self.normalize(input).map_err(io::Error::other)?)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "workspace startup settings are already configured",
                )
            })
    }

    fn roots(
        &self,
        state: &ServerState,
        owner: &str,
    ) -> Result<Vec<(String, PathBuf, bool)>, SettingsError> {
        let store = state
            .storage
            .as_ref()
            .ok_or_else(|| SettingsError::Unavailable("workspace storage unavailable".into()))?;
        let mut roots: Vec<_> = store
            .workspace_roots(owner)
            .map_err(|_| SettingsError::Storage("cannot resolve workspace roots".into()))?
            .into_iter()
            .map(|(id, p, authorized)| (id, self.cwd.join(p), authorized))
            .collect();
        if owner == "local-user" && !roots.iter().any(|(id, _, _)| id == "workspace-local") {
            roots.push(("workspace-local".into(), self.cwd.clone(), true));
        }
        Ok(roots)
    }

    fn binding(
        &self,
        root: PathBuf,
        directory: PathBuf,
        input: WorkspaceSettingsInput,
    ) -> Result<WorkspaceHandle, SettingsError> {
        self.engine.bind_workspace(WorkspaceBinding {
            root,
            directory,
            enabled_sources: input.enabled_sources,
            flag_document: input.flag_document,
        })
    }

    pub(crate) fn bind_registered(
        &self,
        state: &ServerState,
        workspace: &str,
        input: WorkspaceSettingsInput,
    ) -> Result<WorkspaceHandle, SettingsError> {
        let root = self
            .roots(state, "local-user")?
            .into_iter()
            .find(|(id, _, granted)| id == workspace && *granted)
            .ok_or(SettingsError::UnknownWorkspace)?
            .1;
        let input = self.normalize(input)?;
        let handle = self.binding(root.clone(), root, input.clone())?;
        self.overrides
            .lock()
            .map_err(|_| SettingsError::Unavailable("workspace settings unavailable".into()))?
            .insert(workspace.into(), input);
        self.remember(handle, "local-user")
    }

    fn remember(
        &self,
        handle: WorkspaceHandle,
        owner: &str,
    ) -> Result<WorkspaceHandle, SettingsError> {
        let files = self.engine.source_paths(&handle)?;
        self.changes.bind(handle.clone(), files);
        self.opened
            .lock()
            .map_err(|_| SettingsError::Unavailable("workspace registry unavailable".into()))?
            .insert(handle.clone(), owner.into());
        Ok(handle)
    }

    pub(super) fn handles(&self, owner: &str) -> Result<Vec<WorkspaceHandle>, SettingsError> {
        let mut handles: Vec<_> = self
            .opened
            .lock()
            .map_err(|_| SettingsError::Unavailable("workspace registry unavailable".into()))?
            .iter()
            .filter(|(_, bound)| bound.as_str() == owner)
            .map(|(handle, _)| handle.clone())
            .collect();
        handles.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        Ok(handles)
    }

    pub(super) fn locate(
        &self,
        state: &ServerState,
        owner: &str,
        query: super::Selector,
    ) -> Result<WorkspaceHandle, SettingsError> {
        if query.workspace.is_some() && query.directory.is_some() {
            return Err(SettingsError::InvalidRequest(
                "supply workspace or directory".into(),
            ));
        }
        let roots = self.roots(state, owner)?;
        let (id, root, directory) = if let Some(dir) = query.directory {
            if dir.is_empty() {
                return Err(SettingsError::InvalidRequest("empty directory".into()));
            }
            let directory = self
                .cwd
                .join(Path::new(&dir))
                .canonicalize()
                .map_err(|_| SettingsError::UnknownWorkspace)?;
            let (id, root, granted) = roots
                .into_iter()
                .filter_map(|(id, root, granted)| Some((id, root.canonicalize().ok()?, granted)))
                .filter(|(_, root, _)| directory.starts_with(root))
                .max_by_key(|(_, p, granted)| (p.components().count(), *granted))
                .ok_or(SettingsError::UnknownWorkspace)?;
            if !granted {
                return Err(SettingsError::UnknownWorkspace);
            }
            (id, root, directory)
        } else {
            let id = query.workspace.as_deref().unwrap_or("workspace-local");
            let (id, root, _) = roots
                .into_iter()
                .find(|(bound, _, granted)| bound == id && *granted)
                .ok_or(SettingsError::UnknownWorkspace)?;
            (id, root.clone(), root)
        };
        let input = self
            .overrides
            .lock()
            .map_err(|_| SettingsError::Unavailable("workspace settings unavailable".into()))?
            .get(&id)
            .cloned()
            .or_else(|| self.startup.get().cloned())
            .unwrap_or_default();
        self.remember(self.binding(root, directory, input)?, owner)
    }

    pub(super) fn global_handle(&self) -> Result<WorkspaceHandle, SettingsError> {
        if let Some(handle) = self.global_workspace.get() {
            return Ok(handle.clone());
        }
        let handle = self.binding(
            self.cwd.clone(),
            self.cwd.clone(),
            WorkspaceSettingsInput {
                enabled_sources: Some(vec![ConfigSource::User]),
                ..Default::default()
            },
        )?;
        Ok(self.global_workspace.get_or_init(|| handle).clone())
    }

    pub(crate) fn subscribe(
        &self,
        workspace: &WorkspaceHandle,
    ) -> Result<
        tokio::sync::watch::Receiver<Option<core_services::base::settings_events::SettingsChange>>,
        SettingsError,
    > {
        self.changes
            .subscribe(workspace)
            .ok_or(SettingsError::UnknownWorkspace)
    }

    pub(crate) fn close(&self, workspace: &WorkspaceHandle) {
        self.changes.close(workspace);
        self.opened
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(workspace);
        // A dedicated global view may share a physical binding with an explicit user-only workspace.
        if self.global_workspace.get() != Some(workspace) {
            self.engine.close_workspace(workspace);
        }
    }

    pub(crate) async fn prepare_child(
        &self,
        handle: &WorkspaceHandle,
        command: &mut Command,
    ) -> io::Result<ChildSettingsFile> {
        let env = self
            .engine
            .runtime_env(handle)
            .await
            .map_err(io::Error::other)?;
        let raw_flag = self
            .engine
            .flag_document(handle)
            .map_err(io::Error::other)?;
        let file = ChildSettingsFile::attach(command, raw_flag.as_ref())?;
        command.envs(env);
        Ok(file)
    }
}
