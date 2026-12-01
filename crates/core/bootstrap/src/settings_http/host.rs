use crate::{
    ChildSettingsFile, ServerState, WorkspaceSettingsInput,
    service::builtin_runtime::BuiltinRuntime,
};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin, WorkspaceChanges, WorkspaceChangesPlugin,
    settings::{SettingsEngine, SettingsPaths, WorkspaceBinding},
};
use core_contracts::settings::*;
use core_services::base::{SettingsProvider, SettingsWriter};
use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Deref,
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
    // Filesystem discovery and retirement must agree on engine handle reuse.
    // The bindings mutex is exclusively for bookkeeping and never holds filesystem I/O.
    discovery: Mutex<()>,
    executor: tokio::runtime::Handle,
    global_workspace: OnceLock<WorkspaceHandle>,
}

#[derive(Default)]
struct Bindings {
    next_open: u64,
    overrides: HashMap<String, ExplicitOpen>,
    opened: HashMap<WorkspaceHandle, OpenedHandle>,
    idle: HashSet<WorkspaceHandle>,
    reaper_running: bool,
}

struct ExplicitOpen {
    primary: WorkspaceHandle,
    scope: String,
    input: WorkspaceSettingsInput,
}

#[derive(Default)]
struct OpenedHandle {
    // Explicit opens retain the workspace and its subscriber across requests.
    // HTTP-only bindings exist while one or more requests are using them.
    explicit_owner: Option<String>,
    active_users: usize,
}

pub(super) struct WorkspaceLease {
    host: Arc<HostSettings>,
    handle: WorkspaceHandle,
}

impl Deref for WorkspaceLease {
    type Target = WorkspaceHandle;
    fn deref(&self) -> &WorkspaceHandle {
        &self.handle
    }
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        let mut bindings = self.host.bindings.lock().unwrap_or_else(|e| e.into_inner());
        let open = bindings
            .opened
            .get_mut(&self.handle)
            .expect("active workspace lease");
        open.active_users -= 1;
        if open.active_users == 0 && open.explicit_owner.is_none() {
            bindings.idle.insert(self.handle.clone());
            if !bindings.reaper_running {
                bindings.reaper_running = true;
                let host = self.host.clone();
                self.host.executor.spawn_blocking(move || host.reap());
            }
        }
    }
}

impl HostSettings {
    pub(crate) fn schema(
        &self,
        kind: codeagent_plugin_configuration_and_feature_flags::settings::catalog::SchemaKind,
    ) -> serde_json::Value {
        self.engine.schema(kind)
    }

    pub(crate) async fn mount(runtime: &mut BuiltinRuntime) -> io::Result<Self> {
        let paths = SettingsPaths::from_env().map_err(io::Error::other)?;
        let engine = Arc::new(SettingsEngine::new(paths));
        let reader = runtime
            .mount_service::<_, SettingsProvider>(SettingsPlugin, engine.clone())
            .await?;
        let changes = runtime
            .mount_service::<_, WorkspaceChanges>(WorkspaceChangesPlugin, ())
            .await?;
        let writer = runtime
            .service::<SettingsWriter>()
            .map_err(io::Error::other)?;
        Ok(Self {
            engine,
            reader,
            writer,
            changes,
            cwd: std::env::current_dir()?.canonicalize()?,
            startup: OnceLock::new(),
            bindings: Mutex::default(),
            discovery: Mutex::new(()),
            executor: tokio::runtime::Handle::current(),
            global_workspace: OnceLock::new(),
        })
    }

    /// Caller holds discovery so a retiring engine handle cannot be reissued while closing.
    fn retire_idle(&self) {
        let mut retired = Vec::new();
        {
            let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
            for handle in std::mem::take(&mut bindings.idle) {
                if bindings
                    .opened
                    .get(&handle)
                    .is_some_and(|open| open.active_users == 0 && open.explicit_owner.is_none())
                {
                    bindings.opened.remove(&handle);
                    retired.push(handle);
                }
            }
        }
        for handle in retired {
            self.engine.close_workspace(&handle);
        }
    }

    fn reap(&self) {
        let _discovery = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            self.retire_idle();
            let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
            if bindings.idle.is_empty() {
                bindings.reaper_running = false;
                return;
            }
        }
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
        let _discovery = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        self.retire_idle();
        let scope = {
            let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
            bindings.next_open += 1;
            format!("open:{}", bindings.next_open)
        };
        let handle = self.binding(scope.clone(), root.clone(), root, input.clone(), &roots)?;
        let files = self
            .engine
            .source_paths(&handle)
            .inspect_err(|_| self.engine.close_workspace(&handle))?;
        self.changes.bind(handle.clone(), files);
        let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        bindings
            .opened
            .entry(handle.clone())
            .or_default()
            .explicit_owner = Some("local-user".into());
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

    fn lease(
        self: &Arc<Self>,
        open: &mut OpenedHandle,
        handle: &WorkspaceHandle,
    ) -> WorkspaceLease {
        open.active_users += 1;
        WorkspaceLease {
            host: self.clone(),
            handle: handle.clone(),
        }
    }

    pub(super) fn handles(
        self: &Arc<Self>,
        owner: &str,
    ) -> Result<Vec<WorkspaceLease>, SettingsError> {
        let mut bindings = self
            .bindings
            .lock()
            .map_err(|_| SettingsError::Unavailable("workspace registry unavailable".into()))?;
        let mut handles: Vec<_> = bindings
            .opened
            .iter_mut()
            .filter(|(_, bound)| bound.explicit_owner.as_deref() == Some(owner))
            .map(|(handle, bound)| self.lease(bound, handle))
            .collect();
        drop(bindings);
        handles.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        Ok(handles)
    }

    pub(super) fn locate(
        self: &Arc<Self>,
        state: &ServerState,
        owner: &str,
        query: super::Selector,
    ) -> Result<WorkspaceLease, SettingsError> {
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
        let _discovery = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        // Bound pending retirements by active work even when the blocking pool is busy.
        self.retire_idle();
        let (scope, input) = {
            let bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
            match bindings.overrides.get(&id) {
                Some(open) => (open.scope.clone(), open.input.clone()),
                None => (
                    format!("registered:{id}"),
                    self.startup.get().cloned().unwrap_or_default(),
                ),
            }
        };
        let handle = self.binding(scope, root, directory, input, &roots)?;
        Ok(self.lease_resolved(&handle))
    }

    // Discovery still holds its lock. The last earlier reader can have released this
    // handle while the filesystem was being inspected, so cancel its pending retirement.
    fn lease_resolved(self: &Arc<Self>, handle: &WorkspaceHandle) -> WorkspaceLease {
        let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        bindings.idle.remove(handle);
        self.lease(bindings.opened.entry(handle.clone()).or_default(), handle)
    }

    pub(super) async fn global_handle(self: &Arc<Self>) -> Result<WorkspaceHandle, SettingsError> {
        if let Some(handle) = self.global_workspace.get() {
            return Ok(handle.clone());
        }
        let host = self.clone();
        self.executor
            .spawn_blocking(move || {
                let _discovery = host.discovery.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(handle) = host.global_workspace.get() {
                    return Ok(handle.clone());
                }
                let handle = host.binding(
                    "global".to_owned(),
                    host.cwd.clone(),
                    host.cwd.clone(),
                    WorkspaceSettingsInput {
                        enabled_sources: Some(vec![ConfigSource::User]),
                        ..Default::default()
                    },
                    &[],
                )?;
                Ok(host.global_workspace.get_or_init(|| handle).clone())
            })
            .await
            .map_err(|_| {
                SettingsError::Unavailable("global workspace discovery unavailable".into())
            })?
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
        let _discovery = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
        bindings
            .overrides
            .retain(|_, open| &open.primary != workspace);
        if let Some(open) = bindings.opened.get_mut(workspace)
            && open.explicit_owner.take().is_some()
        {
            self.changes.close(workspace);
            if open.active_users == 0 {
                bindings.opened.remove(workspace);
                drop(bindings);
                self.engine.close_workspace(workspace);
            }
        }
    }

    pub(crate) async fn prepare_child(
        self: &Arc<Self>,
        handle: &WorkspaceHandle,
        command: &mut Command,
    ) -> io::Result<ChildSettingsFile> {
        let _lease = {
            let mut bindings = self.bindings.lock().unwrap_or_else(|e| e.into_inner());
            let open = bindings
                .opened
                .get_mut(handle)
                .filter(|open| open.explicit_owner.is_some())
                .ok_or_else(|| io::Error::other(SettingsError::UnknownWorkspace))?;
            self.lease(open, handle)
        };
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

#[cfg(test)]
#[path = "../../tests/unit/settings_http/host.rs"]
mod tests;
