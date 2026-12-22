//! Layered workspace settings. The engine owns accepted physical inputs and immutable workspace snapshots.
pub mod canonical;
pub mod catalog;
pub mod document;
pub mod environment;
mod external;
mod global;
pub(crate) mod global_changes;
mod hooks;
mod io;
mod model_providers;
mod project_patch;
mod snapshot;
mod startup;
pub mod storage;
mod user_files;
mod validation;
mod watch;
mod workspace;

use catalog::FieldCatalog;
use configuration_and_feature_flags_contracts::services::settings_events::SettingsChange;
pub use configuration_and_feature_flags_contracts::settings::WorkspaceBinding;
use configuration_and_feature_flags_contracts::settings::*;
pub use external::{ChangeFuture, ChangeHook};
pub(crate) use global::GlobalView;
pub use model_providers::{ModelProviderWrite, ProjectModelSettings};
pub use startup::StartupSettings;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, mpsc};
pub use validation::validate_registered_fields;
pub use workspace::SettingsPaths;
use workspace::{FileLayer, Input, Workspace};

#[derive(Clone)]
pub struct SettingsEngine {
    inner: Arc<Inner>,
}
struct Inner {
    paths: SettingsPaths,
    startup: Arc<StartupSettings>,
    user_settings_override: Option<storage::FileTarget>,
    state: Mutex<State>,
    catalog_changed: tokio::sync::watch::Sender<()>,
    global_target: OnceLock<storage::FileTarget>,
    watch: Mutex<watch::DirectoryWatch>,
    hook: Mutex<Option<Arc<dyn ChangeHook>>>,
}

#[derive(Default)]
struct State {
    catalog: Arc<FieldCatalog>,
    workspaces: HashMap<WorkspaceHandle, OpenWorkspace>,
    slots: HashMap<PathBuf, Arc<AsyncMutex<()>>>,
    reviews: HashMap<PathBuf, Arc<AsyncMutex<()>>>,
    reload: HashSet<PathBuf>,
    global_record: Option<Arc<Record>>,
    global_user: Option<FileLayer>,
    changes: Option<global_changes::Subscription>,
    records: HashMap<PathBuf, Arc<Record>>,
    snapshots: HashMap<WorkspaceHandle, Arc<SnapshotEntry>>,
    listeners: Vec<mpsc::UnboundedSender<SettingsChange>>,
    observed: HashMap<PathBuf, external::Observation>,
}

struct OpenWorkspace {
    workspace: Arc<Workspace>,
    bindings: usize,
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
            Self::Present(_, hash) => Some(*hash),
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
    startup: Arc<StartupSettings>,
    workspace: Arc<Workspace>,
    records: HashMap<PathBuf, Arc<Record>>,
    snapshot: OnceCell<Arc<snapshot::Snapshot>>,
}

impl State {
    fn prepared_layer(&self, path: &Path) -> bool {
        !self.reload.contains(path) && self.records.contains_key(path)
    }

    fn files(&self) -> impl Iterator<Item = &FileLayer> {
        self.workspaces
            .values()
            .flat_map(|entry| &entry.workspace.layers)
            .flat_map(|(_, input)| input.files())
            .filter(|file| {
                !(file.source == ConfigSource::User && file.family == StorageFamily::CacJson)
            })
            .chain(self.global_user.iter())
    }
    fn references(&self, path: &Path) -> bool {
        self.files().any(|f| f.target.path() == path)
    }

    /// A close can race a reader, writer or reviewer that still owns its per-file lock.
    /// Reclaim those last references after the work drains, including on idle servers.
    fn reclaim_closed_layers(&mut self) {
        let active: HashSet<_> = self.files().map(|f| f.target.path().to_owned()).collect();
        self.slots
            .retain(|p, lock| active.contains(p) || Arc::strong_count(lock) > 1);
        self.reviews
            .retain(|p, lock| active.contains(p) || Arc::strong_count(lock) > 1);
        self.records.retain(|p, _| active.contains(p));
        self.observed.retain(|p, _| active.contains(p));
        self.reload
            .retain(|p| active.contains(p) || self.slots.contains_key(p));
    }

    fn retire_layer(&mut self, path: &Path) {
        self.records.remove(path);
        self.observed.remove(path);
        if self
            .slots
            .get(path)
            .is_some_and(|lock| Arc::strong_count(lock) > 1)
        {
            // An already admitted writer can finish publishing. Recheck its baseline
            // under the same gate on the next load.
            self.reload.insert(path.to_owned());
        } else {
            self.slots.remove(path);
            self.reload.remove(path);
        }
        if self
            .reviews
            .get(path)
            .is_none_or(|lock| Arc::strong_count(lock) == 1)
        {
            self.reviews.remove(path);
        }
    }
}

impl SnapshotEntry {
    async fn built(self: Arc<Self>) -> Result<Arc<snapshot::Snapshot>, SettingsError> {
        if let Some(view) = self.snapshot.get() {
            return Ok(view.clone());
        }
        // The build belongs to this immutable entry, even if its first reader disconnects.
        tokio::spawn(async move {
            self.snapshot
                .get_or_try_init(|| {
                    let entry = self.clone();
                    async move { blocking(move || snapshot::build(&entry, None).map(Arc::new)).await }
                })
                .await
                .cloned()
        })
        .await
        .map_err(|e| SettingsError::Unavailable(e.to_string()))?
    }
}

impl SettingsEngine {
    pub fn new(paths: SettingsPaths) -> Self {
        Self::with_user_target(paths, None, StartupSettings::default())
    }

    pub(crate) fn for_plugin(
        paths: Option<SettingsPaths>,
        settings_dir: Option<&Path>,
        mut startup: StartupSettings,
    ) -> Result<Self, SettingsError> {
        startup.normalize()?;
        if let Some(paths) = paths {
            return Ok(Self::with_user_target(paths, None, startup));
        }
        let paths = SettingsPaths::from_env()?;
        let target = settings_dir
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| storage::FileTarget::resolve(dir, Path::new("settings.json")))
            .transpose()?;
        Ok(Self::with_user_target(paths, target, startup))
    }

    fn with_user_target(
        paths: SettingsPaths,
        user_settings_override: Option<storage::FileTarget>,
        startup: StartupSettings,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                paths,
                startup: Arc::new(startup),
                user_settings_override,
                state: Mutex::new(State {
                    catalog: Arc::new(FieldCatalog::with_builtins()),
                    ..State::default()
                }),
                catalog_changed: tokio::sync::watch::channel(()).0,
                global_target: OnceLock::new(),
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
            state.snapshots.clear();
            self.inner.catalog_changed.send_replace(());
        }
        Ok(())
    }

    /// Generate the public schema from the current plugin registrations.
    pub fn schema(
        &self,
        kind: catalog::SchemaKind,
    ) -> configuration_and_feature_flags_contracts::settings::SettingsValue {
        let catalog = self.state().catalog.clone();
        catalog.schema(kind)
    }

    /// Open or share a workspace. Pair each successful call with one close.
    /// Cordis callers get a BoundWorkspace that performs the close on drop.
    pub fn bind_workspace(
        &self,
        binding: WorkspaceBinding,
    ) -> Result<WorkspaceHandle, SettingsError> {
        let ws = Workspace::resolve(self, binding)?;
        // Reserve the global file when it is available. A broken unrelated global
        // path does not prevent opening a project.
        let _ = self.global_target();
        let mut s = self.state();
        if let Some((id, entry)) = s
            .workspaces
            .iter_mut()
            .find(|(_, entry)| entry.workspace.binding == ws.binding)
        {
            entry.bindings += 1;
            let handle = id.clone();
            drop(s);
            self.sync_watches();
            return Ok(handle);
        }
        // One physical file has one role and one change-event identity.
        let mut roles = HashMap::new();
        if let Some(user) = &s.global_user {
            roles.insert(
                user.target.path(),
                (ConfigSource::User, StorageFamily::Settings),
            );
        }
        for workspace in s
            .workspaces
            .values()
            .map(|entry| entry.workspace.as_ref())
            .chain(std::iter::once(&ws))
        {
            for (source, input) in &workspace.layers {
                for file in input.files() {
                    if !(file.source == ConfigSource::User && file.family == StorageFamily::CacJson)
                        && self
                            .inner
                            .global_target
                            .get()
                            .is_some_and(|g| g.path() == file.target.path())
                    {
                        return Err(SettingsError::InvalidTarget(
                            "global preferences and a settings layer resolve to the same file"
                                .into(),
                        ));
                    }
                    if roles
                        .insert(file.target.path(), (*source, file.family))
                        .is_some_and(|other| other != (*source, file.family))
                    {
                        return Err(SettingsError::InvalidTarget(
                            "distinct enabled layers resolve to the same settings file".into(),
                        ));
                    }
                }
            }
        }
        for (_, input) in &ws.layers {
            for file in input.files() {
                if !(file.source == ConfigSource::User && file.family == StorageFamily::CacJson)
                    && !s.references(file.target.path())
                {
                    // A reader admitted before the final close may have finished loading
                    // this path while its directory had no watch.
                    s.retire_layer(file.target.path());
                }
            }
        }
        static NEXT_HANDLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_HANDLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let handle = WorkspaceHandle::new(format!("settings-{id}"));
        s.workspaces.insert(
            handle.clone(),
            OpenWorkspace {
                workspace: Arc::new(ws),
                bindings: 1,
            },
        );
        drop(s);
        self.sync_watches();
        Ok(handle)
    }
    pub fn close_workspace(&self, handle: &WorkspaceHandle) {
        let mut state = self.state();
        let Some(entry) = state.workspaces.get_mut(handle) else {
            return;
        };
        entry.bindings -= 1;
        if entry.bindings != 0 {
            return;
        }
        let closed = state
            .workspaces
            .remove(handle)
            .expect("binding is present")
            .workspace;
        state.snapshots.remove(handle);
        for (_, input) in &closed.layers {
            for file in input.files() {
                if file.source == ConfigSource::User && file.family == StorageFamily::CacJson {
                    continue;
                }
                let path = file.target.path();
                if !state.references(path) {
                    state.retire_layer(path);
                }
            }
        }
        drop(state);
        self.sync_watches();
    }
    fn workspace(&self, handle: &WorkspaceHandle) -> Result<Arc<Workspace>, SettingsError> {
        self.state()
            .workspaces
            .get(handle)
            .map(|entry| entry.workspace.clone())
            .ok_or(SettingsError::UnknownWorkspace)
    }
    fn gate(&self, path: &Path) -> Arc<AsyncMutex<()>> {
        self.state()
            .slots
            .entry(path.to_owned())
            .or_default()
            .clone()
    }
    fn review_gate(&self, path: &Path) -> Arc<AsyncMutex<()>> {
        self.state()
            .reviews
            .entry(path.to_owned())
            .or_default()
            .clone()
    }
    pub(crate) fn target_files(
        &self,
        w: &WorkspaceHandle,
        source: WritableSource,
    ) -> Result<(FileLayer, Option<FileLayer>), SettingsError> {
        let ws = self.workspace(w)?;
        let kind = ConfigSource::from(source);
        match ws.input(kind) {
            Input::Files { settings, cac_json } if settings.writable == Some(source) => {
                Ok(((**settings).clone(), cac_json.as_deref().cloned()))
            }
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
        self.read_config_as(None, handle, source).await
    }
    pub async fn read_config_as(
        &self,
        viewer_owner: Option<&str>,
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
        let built = match viewer_owner {
            None => entry.built().await?,
            Some(owner) => {
                let owner = owner.to_owned();
                blocking(move || snapshot::build(&entry, Some(&owner)).map(Arc::new)).await?
            }
        };
        let snapshot = &built.view;
        match source {
            None => Ok(ConfigRead::Workspace((*snapshot).clone())),
            Some(source) => Ok(ConfigRead::Layer(LayerConfigView {
                layer: snapshot
                    .layers
                    .iter()
                    .find(|l| l.source == source)
                    .expect("complete snapshot")
                    .clone(),
                effective_hash: snapshot.effective_hash,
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
            {
                let s = self.state();
                if let Some(entry) = s.snapshots.get(handle) {
                    return Ok(entry.clone());
                }
            }
            for (_, input) in &ws.layers {
                for file in input.files() {
                    if file.source == ConfigSource::User && file.family == StorageFamily::CacJson {
                        self.global_record(&file.target).await?;
                    } else {
                        self.ensure_loaded(file).await?;
                    }
                }
            }
            let mut s = self.state();
            if !s.workspaces.contains_key(handle) {
                return Err(SettingsError::UnknownWorkspace);
            }
            if let Some(entry) = s.snapshots.get(handle) {
                return Ok(entry.clone());
            }
            let missing_prepared = ws.layers.iter().any(|(_, input)| {
                input.files().any(|file| {
                    if file.source == ConfigSource::User && file.family == StorageFamily::CacJson {
                        s.global_record.is_none()
                    } else {
                        !s.prepared_layer(file.target.path())
                    }
                })
            });
            if missing_prepared {
                continue;
            }
            let mut records = HashMap::new();
            for (_, input) in &ws.layers {
                for file in input.files() {
                    let path = file.target.path();
                    let record = if file.source == ConfigSource::User
                        && file.family == StorageFamily::CacJson
                    {
                        s.global_record.clone().ok_or_else(|| {
                            SettingsError::Unavailable("source was retired".into())
                        })?
                    } else {
                        s.records
                            .get(path)
                            .ok_or_else(|| SettingsError::Unavailable("source was retired".into()))?
                            .clone()
                    };
                    records.insert(path.to_owned(), record);
                }
            }
            let entry = Arc::new(SnapshotEntry {
                workspace: ws.clone(),
                startup: self.inner.startup.clone(),
                catalog: s.catalog.clone(),
                records,
                snapshot: OnceCell::new(),
            });
            s.snapshots.insert(handle.clone(), entry.clone());
            return Ok(entry);
        }
    }
    pub async fn write_fields(
        &self,
        w: &WorkspaceHandle,
        c: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
        self.write_scoped(None, w, c).await
    }
    pub async fn apply_mutation(
        &self,
        w: &WorkspaceHandle,
        source: WritableSource,
        mutation: SettingsMutation,
    ) -> Result<WriteResult, SettingsError> {
        self.apply_mutation_scoped(None, w, source, mutation).await
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, SettingsError> + Send + 'static,
) -> Result<T, SettingsError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| SettingsError::Unavailable(e.to_string()))?
}
