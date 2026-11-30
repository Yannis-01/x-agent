//! Layered workspace settings. The engine owns accepted physical inputs and immutable workspace snapshots.
pub mod canonical;
pub mod catalog;
pub mod document;
pub mod environment;
mod external;
mod global;
mod io;
mod snapshot;
pub mod storage;
mod watch;
mod workspace;

use catalog::FieldCatalog;
use core_contracts::settings::*;
use core_services::base::settings_events::SettingsChange;
use core_services::base::{SettingsBackend, SettingsFuture};
pub use external::{ChangeFuture, ChangeHook};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, mpsc};
use workspace::{FileLayer, Input, Workspace};
pub use workspace::{SettingsPaths, WorkspaceBinding};

#[derive(Clone)]
pub struct SettingsEngine {
    inner: Arc<Inner>,
}
struct Inner {
    paths: SettingsPaths,
    state: Mutex<State>,
    scan_gate: AsyncMutex<()>,
    watch: Mutex<watch::DirectoryWatch>,
    hook: Mutex<Option<Arc<dyn ChangeHook>>>,
}

#[derive(Default)]
struct State {
    catalog: Arc<FieldCatalog>,
    catalog_epoch: u64,
    workspaces: HashMap<WorkspaceHandle, Arc<Workspace>>,
    slots: HashMap<PathBuf, Arc<AsyncMutex<()>>>,
    records: HashMap<PathBuf, Arc<Record>>,
    prepared: HashMap<(PathBuf, ConfigSource), u64>,
    snapshots: HashMap<WorkspaceHandle, Arc<SnapshotEntry>>,
    listeners: Vec<mpsc::UnboundedSender<SettingsChange>>,
    observed: HashMap<PathBuf, external::Observation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Disk {
    Missing,
    Present(Arc<Document>, LayerHash),
    Invalid(String),
}

impl Disk {
    fn from_document(document: Option<Document>) -> Result<Self, SettingsError> {
        match document {
            Some(document) => {
                let hash = canonical::layer_hash(&document)?;
                Ok(Self::Present(Arc::new(document), hash))
            }
            None => Ok(Self::Missing),
        }
    }
    fn writable_hash(&self) -> Option<LayerHash> {
        match self {
            Self::Missing => Some(canonical::missing_hash()),
            Self::Present(_, hash) => Some(hash.clone()),
            Self::Invalid(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    disk: Disk,
    diagnostic: Option<String>,
}
struct SnapshotEntry {
    catalog: Arc<FieldCatalog>,
    workspace: Arc<Workspace>,
    records: HashMap<PathBuf, Arc<Record>>,
    snapshot: OnceCell<Arc<WorkspaceConfigView>>,
}

impl SettingsEngine {
    pub fn new(paths: SettingsPaths) -> Self {
        Self {
            inner: Arc::new(Inner {
                paths,
                state: Mutex::new(State::default()),
                scan_gate: AsyncMutex::new(()),
                watch: Mutex::default(),
                hook: Mutex::new(None),
            }),
        }
    }
    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn register_fields(&self, registration: Registration) -> Result<(), SettingsError> {
        let mut state = self.state();
        let mut catalog = (*state.catalog).clone();
        if catalog.register(registration)? {
            state.catalog = Arc::new(catalog);
            state.catalog_epoch += 1;
            state.snapshots.clear();
        }
        Ok(())
    }
    pub fn bind_workspace(
        &self,
        binding: WorkspaceBinding,
    ) -> Result<WorkspaceHandle, SettingsError> {
        let ws = Workspace::resolve(&self.inner.paths, binding)?;
        let mut s = self.state();
        if let Some((id, _)) = s.workspaces.iter().find(|(_, v)| v.binding == ws.binding) {
            let handle = id.clone();
            drop(s);
            self.sync_watches();
            return Ok(handle);
        }
        // One physical file has one trust level and one change-event identity.
        let mut roles = HashMap::new();
        for workspace in s
            .workspaces
            .values()
            .map(Arc::as_ref)
            .chain(std::iter::once(&ws))
        {
            for (source, input) in &workspace.layers {
                if let Input::File(file) = input
                    && roles
                        .insert(file.target.path(), *source)
                        .is_some_and(|other| other != *source)
                {
                    return Err(SettingsError::InvalidTarget(
                        "distinct enabled layers resolve to the same settings file".into(),
                    ));
                }
            }
        }
        static NEXT_HANDLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_HANDLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let handle = WorkspaceHandle::new(format!("settings-{id}"));
        s.workspaces.insert(handle.clone(), Arc::new(ws));
        drop(s);
        self.sync_watches();
        Ok(handle)
    }
    pub fn close_workspace(&self, handle: &WorkspaceHandle) {
        let mut state = self.state();
        let Some(closed) = state.workspaces.remove(handle) else {
            return;
        };
        state.snapshots.remove(handle);
        for (_, input) in &closed.layers {
            let Input::File(file) = input else { continue };
            if !matches!(file.source, ConfigSource::Project | ConfigSource::Local) {
                continue;
            }
            let path = file.target.path();
            let referenced = state.workspaces.values().any(|w| {
                w.layers
                    .iter()
                    .any(|(_, i)| matches!(i,Input::File(f) if f.target.path()==path))
            });
            if referenced
                || state
                    .slots
                    .get(path)
                    .is_some_and(|lock| Arc::strong_count(lock) > 1)
            {
                continue;
            }
            state.records.remove(path);
            state.prepared.retain(|(p, _), _| p != path);
            state.observed.remove(path);
            state.slots.remove(path);
        }
        drop(state);
        self.sync_watches();
    }
    fn workspace(&self, handle: &WorkspaceHandle) -> Result<Arc<Workspace>, SettingsError> {
        self.state()
            .workspaces
            .get(handle)
            .cloned()
            .ok_or(SettingsError::UnknownWorkspace)
    }
    /// Host-only startup input for managed child processes. Never serialize this into an API response.
    pub fn flag_document(
        &self,
        handle: &WorkspaceHandle,
    ) -> Result<Option<Document>, SettingsError> {
        Ok(self.workspace(handle)?.binding.flag_document.clone())
    }
    pub fn source_paths(&self, handle: &WorkspaceHandle) -> Result<Vec<PathBuf>, SettingsError> {
        Ok(self
            .workspace(handle)?
            .layers
            .iter()
            .filter_map(|(_, input)| match input {
                Input::File(file) => Some(file.target.path().to_owned()),
                _ => None,
            })
            .collect())
    }
    fn gate(&self, path: &Path) -> Arc<AsyncMutex<()>> {
        self.state()
            .slots
            .entry(path.to_owned())
            .or_default()
            .clone()
    }
    pub(crate) fn target(
        &self,
        w: &WorkspaceHandle,
        source: WritableSource,
    ) -> Result<FileLayer, SettingsError> {
        let ws = self.workspace(w)?;
        let kind = ConfigSource::from(source);
        match ws.input(kind) {
            Input::File(file) if file.writable == Some(source) => Ok(file.clone()),
            Input::Disabled => Err(SettingsError::SourceDisabled { source: kind }),
            _ => Err(SettingsError::InvalidTarget(
                "settings layer is read-only".into(),
            )),
        }
    }
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<SettingsChange> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.state().listeners.push(tx);
        rx
    }
    pub async fn read_config(
        &self,
        handle: &WorkspaceHandle,
        source: Option<ConfigSource>,
    ) -> Result<ConfigRead, SettingsError> {
        let ws = self.workspace(handle)?;
        if let Some(source) = source
            && matches!(ws.input(source), Input::Disabled)
        {
            return Err(SettingsError::SourceDisabled { source });
        }
        let entry = self.entry(handle, ws).await?;
        let snapshot =
            if let Some(view) = entry.snapshot.get() {
                view.clone()
            } else {
                // Once initialization has started, losing one request cannot cancel the shared merge.
                tokio::spawn(async move {
                    entry.snapshot.get_or_try_init(||{
                    let entry=entry.clone();
                    async move{blocking(move||snapshot::build(&entry).map(Arc::new)).await}
                }).await.cloned()
                })
                .await
                .map_err(|e| SettingsError::Unavailable(e.to_string()))??
            };
        match source {
            None => Ok(ConfigRead::Workspace((*snapshot).clone())),
            Some(source) => Ok(ConfigRead::Layer(LayerConfigView {
                layer: snapshot
                    .layers
                    .iter()
                    .find(|l| l.source == source)
                    .expect("complete snapshot")
                    .clone(),
                effective_hash: snapshot.effective_hash.clone(),
                diagnostics: snapshot
                    .diagnostics
                    .iter()
                    .filter(|d| d.source == Some(source))
                    .cloned()
                    .collect(),
            })),
        }
    }
    async fn entry(
        &self,
        handle: &WorkspaceHandle,
        ws: Arc<Workspace>,
    ) -> Result<Arc<SnapshotEntry>, SettingsError> {
        loop {
            let epoch = {
                let s = self.state();
                if let Some(entry) = s.snapshots.get(handle) {
                    return Ok(entry.clone());
                }
                s.catalog_epoch
            };
            for (_, input) in &ws.layers {
                if let Input::File(file) = input {
                    self.ensure_loaded(file).await?;
                }
            }
            let mut s = self.state();
            if !s.workspaces.contains_key(handle) {
                return Err(SettingsError::UnknownWorkspace);
            }
            if s.catalog_epoch != epoch {
                continue;
            }
            if let Some(entry) = s.snapshots.get(handle) {
                return Ok(entry.clone());
            }
            if ws.layers.iter().any(|(_, input)| {
                matches!(input, Input::File(file)
                if s.prepared.get(&(file.target.path().to_owned(),file.source)) != Some(&epoch))
            }) {
                continue;
            }
            let mut records = HashMap::new();
            for (_, input) in &ws.layers {
                if let Input::File(file) = input {
                    let path = file.target.path();
                    records.insert(
                        path.to_owned(),
                        s.records
                            .get(path)
                            .ok_or_else(|| SettingsError::Unavailable("source was retired".into()))?
                            .clone(),
                    );
                }
            }
            let entry = Arc::new(SnapshotEntry {
                workspace: ws.clone(),
                catalog: s.catalog.clone(),
                records,
                snapshot: OnceCell::new(),
            });
            s.snapshots.insert(handle.clone(), entry.clone());
            return Ok(entry);
        }
    }
    pub async fn validate_change(
        &self,
        handle: &WorkspaceHandle,
        change: &WriteFields,
    ) -> Result<(), SettingsError> {
        let file = self.target(handle, change.source)?;
        self.ensure_loaded(&file).await?;
        let (record, catalog) = {
            let s = self.state();
            (
                s.records
                    .get(file.target.path())
                    .cloned()
                    .ok_or(SettingsError::UnknownWorkspace)?,
                s.catalog.clone(),
            )
        };
        let raw = match &record.disk {
            Disk::Present(raw, _) => raw.as_ref().clone(),
            Disk::Missing => Document::new(),
            Disk::Invalid(message) => return Err(SettingsError::SourceSyntax(message.clone())),
        };
        let current = record.disk.writable_hash().expect("valid input");
        if current != change.hash {
            return Err(SettingsError::LayerHashConflict {
                source: change.source,
                expected_hash: change.hash.clone(),
                current_hash: current,
            });
        }
        catalog.validate_change(change.source, &raw, &change.mutation)
    }
    pub async fn write_fields(
        &self,
        w: &WorkspaceHandle,
        c: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
        self.write_scoped(None, w, c).await
    }
}

impl SettingsBackend for SettingsEngine {
    fn register_fields(&self, r: Registration) -> Result<(), SettingsError> {
        self.register_fields(r)
    }
    fn read_config<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        s: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Box::pin(self.read_config(w, s))
    }
    fn write_fields<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        c: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(self.write_fields(w, c))
    }
    fn write_fields_as<'a>(
        &'a self,
        owner: &'a str,
        w: &'a WorkspaceHandle,
        c: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(self.write_scoped(Some(owner.to_owned()), w, c))
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, SettingsError> + Send + 'static,
) -> Result<T, SettingsError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| SettingsError::Unavailable(e.to_string()))?
}
