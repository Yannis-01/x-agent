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
    bindings: Mutex<Bindings>,
    global_workspace: OnceLock<WorkspaceHandle>,
}

#[derive(Default)]
struct Bindings {
    next_open: u64,
    overrides: HashMap<String, ExplicitOpen>,
    opened: HashMap<WorkspaceHandle, OpenedHandle>,
}

struct ExplicitOpen {
    primary: WorkspaceHandle,
    scope: String,
    input: WorkspaceSettingsInput,
}

struct OpenedHandle {
    owner: String,
    primary: Option<WorkspaceHandle>,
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
            bindings: Mutex::default(),
            global_workspace: OnceLock::new(),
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
        let registered = store
            .workspace_roots(owner)
            .map_err(|_| SettingsError::Storage("cannot resolve workspace roots".into()))?;
        let has_default = registered.iter().any(|(id, _, _)| id == "workspace-local");
        let mut roots: Vec<_> = registered
            .into_iter()
            .filter_map(|(id, p, authorized)| {
                Some((id, self.cwd.join(p).canonicalize().ok()?, authorized))
            })
            .collect();
        if owner == "local-user" && !has_default && Self::directory_granted(&roots, &self.cwd) {
            roots.push(("workspace-local".into(), self.cwd.clone(), true));
        }
        Ok(roots)
    }

    // An unregistered directory is allowed only for the launch-directory fallback.
    // When roots overlap, the most specific registration decides, with denial winning ties.
    fn most_specific<'a>(
        roots: &'a [(String, PathBuf, bool)],
        directory: &Path,
    ) -> Option<&'a (String, PathBuf, bool)> {
        roots
            .iter()
            .filter(|(_, root, _)| directory.starts_with(root))
            .max_by_key(|(_, root, granted)| (root.components().count(), !granted))
    }

    fn directory_granted(roots: &[(String, PathBuf, bool)], directory: &Path) -> bool {
        Self::most_specific(roots, directory).is_none_or(|(_, _, granted)| *granted)
    }

    fn binding(
        &self,
        scope: String,
        root: PathBuf,
        directory: PathBuf,
        input: WorkspaceSettingsInput,
        roots: &[(String, PathBuf, bool)],
    ) -> Result<WorkspaceHandle, SettingsError> {
        self.engine.bind_workspace_in(
            Some(scope),
            WorkspaceBinding {
                root,
                directory,
                enabled_sources: input.enabled_sources,
                flag_document: input.flag_document,
            },
            |path| Self::directory_granted(roots, path),
        )
    }

    pub(crate) fn bind_registered(
        &self,
        state: &ServerState,
        workspace: &str,
        input: WorkspaceSettingsInput,
    ) -> Result<WorkspaceHandle, SettingsError> {
        let roots = self.roots(state, "local-user")?;
        let root = roots
            .iter()
            .find(|(id, _, granted)| id == workspace && *granted)
            .ok_or(SettingsError::UnknownWorkspace)?
            .1
            .clone();
        if !Self::directory_granted(&roots, &root) {
            return Err(SettingsError::UnknownWorkspace);
        }
        let input = self.normalize(input)?;
        let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        bindings.next_open += 1;
        let scope = format!("open:{}", bindings.next_open);
        let handle = self.binding(scope.clone(), root.clone(), root, input.clone(), &roots)?;
        self.remember(&mut bindings, &handle, "local-user", Some(handle.clone()))?;
        bindings.overrides.insert(
            workspace.into(),
            ExplicitOpen {
                primary: handle.clone(),
                scope,
                input,
            },
        );
        Ok(handle)
    }

    fn remember(
        &self,
        bindings: &mut Bindings,
        handle: &WorkspaceHandle,
        owner: &str,
        primary: Option<WorkspaceHandle>,
    ) -> Result<(), SettingsError> {
        if bindings.opened.contains_key(handle) {
            return Ok(());
        }
        let files = self.engine.source_paths(handle)?;
        self.changes.bind(handle.clone(), files);
        bindings.opened.insert(
            handle.clone(),
            OpenedHandle {
                owner: owner.into(),
                primary,
            },
        );
        Ok(())
    }

    pub(super) fn handles(&self, owner: &str) -> Result<Vec<WorkspaceHandle>, SettingsError> {
        let mut handles: Vec<_> = self
            .bindings
            .lock()
            .map_err(|_| SettingsError::Unavailable("workspace registry unavailable".into()))?
            .opened
            .iter()
            .filter(|(_, bound)| bound.owner == owner)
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
            let (id, root, granted) =
                Self::most_specific(&roots, &directory).ok_or(SettingsError::UnknownWorkspace)?;
            if !granted {
                return Err(SettingsError::UnknownWorkspace);
            }
            (id.clone(), root.clone(), directory)
        } else {
            let id = query.workspace.as_deref().unwrap_or("workspace-local");
            let (id, root, _) = roots
                .iter()
                .find(|(bound, _, granted)| bound == id && *granted)
                .ok_or(SettingsError::UnknownWorkspace)?;
            if !Self::directory_granted(&roots, root) {
                return Err(SettingsError::UnknownWorkspace);
            }
            (id.clone(), root.clone(), root.clone())
        };
        let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        let (scope, input, primary) = match bindings.overrides.get(&id) {
            Some(open) => (
                open.scope.clone(),
                open.input.clone(),
                Some(open.primary.clone()),
            ),
            None => (
                format!("registered:{id}"),
                self.startup.get().cloned().unwrap_or_default(),
                None,
            ),
        };
        let handle = self.binding(scope, root, directory, input, &roots)?;
        self.remember(&mut bindings, &handle, owner, primary)?;
        Ok(handle)
    }

    pub(super) fn global_handle(&self) -> Result<WorkspaceHandle, SettingsError> {
        if let Some(handle) = self.global_workspace.get() {
            return Ok(handle.clone());
        }
        let handle = self.binding(
            "global".to_owned(),
            self.cwd.clone(),
            self.cwd.clone(),
            WorkspaceSettingsInput {
                enabled_sources: Some(vec![ConfigSource::User]),
                ..Default::default()
            },
            &[],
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
        let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        bindings
            .overrides
            .retain(|_, open| &open.primary != workspace);
        bindings.opened.retain(|handle, open| {
            if handle != workspace && open.primary.as_ref() != Some(workspace) {
                return true;
            }
            self.changes.close(handle);
            self.engine.close_workspace(handle);
            false
        });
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
