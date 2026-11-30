//! Host-neutral resolution, single-flight imports and dependency invalidation.
use super::{ModuleError, ModuleExports};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, RwLock},
};

#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct ModuleId {
    pub namespace: String,
    pub id: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleRequest {
    pub namespace: String,
    pub specifier: String,
    pub base: PathBuf,
}
impl ModuleRequest {
    pub fn new(specifier: impl Into<String>, base: PathBuf) -> Self {
        Self {
            namespace: String::new(),
            specifier: specifier.into(),
            base,
        }
    }
    pub fn in_namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = namespace.into();
        self
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleLocation {
    pub key: ModuleId,
    pub source: Option<PathBuf>,
    pub manifest: Option<PathBuf>,
}
pub struct ModuleDefinition {
    pub exports: ModuleExports,
    /// Canonical identities, including re-export edges, supplied by the host.
    pub dependencies: Vec<ModuleId>,
}
pub trait ModuleProvider: Send + Sync + 'static {
    fn resolve(&self, request: &ModuleRequest) -> Result<ModuleLocation, ModuleError>;
    fn load(
        &self,
        location: ModuleLocation,
    ) -> BoxFuture<'static, Result<ModuleDefinition, ModuleError>>;
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleSnapshot {
    pub location: ModuleLocation,
    pub dependencies: Vec<ModuleId>,
    pub revision: u64,
}
#[derive(Clone)]
pub struct ImportedModule {
    pub snapshot: ModuleSnapshot,
    pub exports: Arc<ModuleExports>,
}
type ImportResult = Result<Arc<ImportedModule>, Arc<str>>;
type ImportFuture = Shared<BoxFuture<'static, ImportResult>>;
type Loading = (ImportFuture, Arc<()>);
type SourceFiles = Vec<(PathBuf, Vec<u8>)>;
fn source_files(location: &ModuleLocation) -> Result<SourceFiles, ModuleError> {
    [location.source.as_ref(), location.manifest.as_ref()]
        .into_iter()
        .flatten()
        .map(|path| {
            std::fs::read(path)
                .map(|bytes| (path.clone(), bytes))
                .map_err(|error| ModuleError::Import(error.to_string().into()))
        })
        .collect()
}
struct Slot {
    sources: SourceFiles,
    revision: u64,
    ready: Option<Arc<ImportedModule>>,
    loading: Option<Loading>,
    builtin: bool,
}
#[derive(Default)]
struct State {
    next: u64,
    provider: Option<Arc<dyn ModuleProvider>>,
    slots: BTreeMap<ModuleId, Slot>,
    aliases: BTreeMap<ModuleId, ModuleId>,
}
impl State {
    fn revision(&mut self) -> u64 {
        self.next = self.next.checked_add(1).expect("module revision exhausted");
        self.next
    }
    fn canonical(&self, key: &ModuleId) -> ModuleId {
        self.aliases.get(key).unwrap_or(key).clone()
    }
    fn affected(&self, changed: &[ModuleId]) -> Vec<ModuleId> {
        let mut affected: BTreeSet<_> = changed.iter().map(|key| self.canonical(key)).collect();
        loop {
            let before = affected.len();
            for (key, slot) in &self.slots {
                if slot.ready.as_ref().is_some_and(|module| {
                    module
                        .snapshot
                        .dependencies
                        .iter()
                        .any(|dep| affected.contains(&self.canonical(dep)))
                }) {
                    affected.insert(key.clone());
                }
            }
            if affected.len() == before {
                break;
            }
        }
        affected.into_iter().collect()
    }
}

#[derive(Clone, Default)]
pub struct ModuleCatalog(Arc<RwLock<State>>);
impl ModuleCatalog {
    pub fn with_provider(provider: Arc<dyn ModuleProvider>) -> Self {
        Self(Arc::new(RwLock::new(State {
            provider: Some(provider),
            ..Default::default()
        })))
    }
    pub fn register(
        &self,
        name: &str,
        exports: ModuleExports,
        builtin: bool,
    ) -> Result<(), ModuleError> {
        self.register_definition(
            ModuleLocation {
                key: ModuleId {
                    namespace: String::new(),
                    id: name.into(),
                },
                source: None,
                manifest: None,
            },
            ModuleDefinition {
                exports,
                dependencies: Vec::new(),
            },
            builtin,
        )
    }
    pub fn register_definition(
        &self,
        location: ModuleLocation,
        definition: ModuleDefinition,
        builtin: bool,
    ) -> Result<(), ModuleError> {
        let sources = source_files(&location)?;
        let mut state = self.0.write().unwrap();
        if location.key.id.trim().is_empty()
            || state.slots.contains_key(&location.key)
            || state.aliases.contains_key(&location.key)
        {
            return Err(ModuleError::InvalidName(location.key.id));
        }
        let revision = state.revision();
        state.slots.insert(
            location.key.clone(),
            Slot {
                sources,
                revision,
                ready: Some(Arc::new(ImportedModule {
                    snapshot: ModuleSnapshot {
                        location,
                        dependencies: definition.dependencies,
                        revision,
                    },
                    exports: Arc::new(definition.exports),
                })),
                loading: None,
                builtin,
            },
        );
        Ok(())
    }
    pub fn alias(&self, name: &str, target: &str) -> Result<(), ModuleError> {
        let mut state = self.0.write().unwrap();
        let key = ModuleId {
            namespace: String::new(),
            id: name.into(),
        };
        let target = state.canonical(&ModuleId {
            namespace: String::new(),
            id: target.into(),
        });
        if name.trim().is_empty()
            || state.slots.contains_key(&key)
            || state.aliases.contains_key(&key)
        {
            return Err(ModuleError::InvalidName(name.into()));
        }
        if !state.slots.contains_key(&target) {
            return Err(ModuleError::NotFound(target.id));
        }
        state.aliases.insert(key, target);
        Ok(())
    }
    pub fn import(&self, name: &str) -> Result<Arc<ModuleExports>, ModuleError> {
        let state = self.0.read().unwrap();
        let key = state.canonical(&ModuleId {
            namespace: String::new(),
            id: name.into(),
        });
        state
            .slots
            .get(&key)
            .and_then(|slot| slot.ready.as_ref())
            .map(|module| module.exports.clone())
            .ok_or_else(|| ModuleError::NotFound(name.into()))
    }
    pub fn builtins(&self) -> Vec<String> {
        let state = self.0.read().unwrap();
        let mut names: Vec<_> = state
            .slots
            .iter()
            .filter(|(key, slot)| key.namespace.is_empty() && slot.builtin)
            .map(|(key, _)| key.id.clone())
            .collect();
        names.extend(
            state
                .aliases
                .iter()
                .filter(|(key, target)| {
                    key.namespace.is_empty()
                        && state.slots.get(*target).is_some_and(|slot| slot.builtin)
                })
                .map(|(key, _)| key.id.clone()),
        );
        names.sort();
        names
    }
    pub fn resolve_sync(&self, request: &ModuleRequest) -> Result<ModuleLocation, ModuleError> {
        let (provider, key) = {
            let state = self.0.read().unwrap();
            let key = state.canonical(&ModuleId {
                namespace: request.namespace.clone(),
                id: request.specifier.clone(),
            });
            if let Some(module) = state.slots.get(&key).and_then(|slot| slot.ready.as_ref()) {
                return Ok(module.snapshot.location.clone());
            }
            let provider = state
                .provider
                .clone()
                .ok_or_else(|| ModuleError::NotFound(request.specifier.clone()))?;
            (provider, key)
        };
        let resolved = ModuleRequest {
            namespace: key.namespace,
            specifier: key.id,
            base: request.base.clone(),
        };
        let location = crate::panic_boundary::run(|| provider.resolve(&resolved))
            .map_err(|_| ModuleError::Import("resolver panicked".into()))??;
        if location.key.id.is_empty() || location.key.namespace != request.namespace {
            return Err(ModuleError::Import(
                "resolver changed the module namespace or returned an empty identity".into(),
            ));
        }
        Ok(location)
    }
    pub async fn import_from(
        &self,
        request: ModuleRequest,
    ) -> Result<Arc<ImportedModule>, ModuleError> {
        let root = self.import_one(request).await?;
        let mut visited = BTreeSet::from([root.snapshot.location.key.clone()]);
        let mut pending = root.snapshot.dependencies.clone();
        while let Some(key) = pending.pop() {
            if !visited.insert(key.clone()) {
                continue;
            }
            let base = root
                .snapshot
                .location
                .source
                .as_ref()
                .and_then(|path| path.parent())
                .map(PathBuf::from)
                .unwrap_or_default();
            let module = self
                .import_one(ModuleRequest::new(&key.id, base).in_namespace(&key.namespace))
                .await?;
            if module.snapshot.location.key != key {
                return Err(ModuleError::Import(
                    "dependency metadata must use canonical module identities".into(),
                ));
            }
            pending.extend(module.snapshot.dependencies.iter().cloned());
        }
        let state = self.0.read().unwrap();
        if !state
            .slots
            .get(&root.snapshot.location.key)
            .is_some_and(|slot| slot.revision == root.snapshot.revision)
        {
            return Err(ModuleError::Import(
                "module invalidated while importing its dependencies".into(),
            ));
        }
        Ok(root)
    }
    async fn import_one(&self, request: ModuleRequest) -> Result<Arc<ImportedModule>, ModuleError> {
        let location = self.resolve_sync(&request)?;
        let import_key = location.key.clone();
        let future = {
            let mut state = self.0.write().unwrap();
            if let Some(module) = state
                .slots
                .get(&location.key)
                .and_then(|slot| slot.ready.as_ref())
            {
                return Ok(module.clone());
            }
            if let Some(loading) = state
                .slots
                .get(&location.key)
                .and_then(|slot| slot.loading.as_ref())
            {
                loading.clone()
            } else {
                let provider = state
                    .provider
                    .clone()
                    .ok_or_else(|| ModuleError::NotFound(request.specifier))?;
                let revision = state.revision();
                let catalog = Arc::downgrade(&self.0);
                let key = location.key.clone();
                let slot_key = key.clone();
                let token = Arc::new(());
                let executing = token.clone();
                let future = async move {
                    let sources = source_files(&location)
                        .map_err(|error| Arc::<str>::from(error.to_string()))?;
                    let loaded = std::panic::AssertUnwindSafe(async {
                        crate::execution::in_node(
                            crate::wait_graph::WaitNode::Task(Arc::as_ptr(&executing) as usize),
                            async { provider.load(location.clone()).await },
                        )
                        .await
                    })
                    .catch_unwind()
                    .await
                    .map_err(|panic| {
                        crate::panic_boundary::discard(panic);
                        Arc::<str>::from("module provider panicked")
                    })?;
                    let definition = loaded.map_err(|error| Arc::<str>::from(error.to_string()))?;
                    if source_files(&location)
                        .map_err(|error| Arc::<str>::from(error.to_string()))?
                        != sources
                    {
                        return Err(Arc::<str>::from(
                            "module source changed while loading; retry the import",
                        ));
                    }
                    let module = Arc::new(ImportedModule {
                        snapshot: ModuleSnapshot {
                            location,
                            dependencies: definition.dependencies,
                            revision,
                        },
                        exports: Arc::new(definition.exports),
                    });
                    let catalog = catalog
                        .upgrade()
                        .ok_or_else(|| Arc::<str>::from("module catalog closed"))?;
                    let mut state = catalog.write().unwrap();
                    let slot = state
                        .slots
                        .get_mut(&key)
                        .filter(|slot| slot.revision == revision)
                        .ok_or_else(|| Arc::<str>::from("module invalidated while importing"))?;
                    slot.sources = sources;
                    slot.ready = Some(module.clone());
                    // The future must not retain itself through its captured state.
                    slot.loading = None;
                    Ok(module)
                }
                .boxed()
                .shared();
                state.slots.insert(
                    slot_key,
                    Slot {
                        sources: Vec::new(),
                        revision,
                        ready: None,
                        loading: Some((future.clone(), token.clone())),
                        builtin: false,
                    },
                );
                (future, token)
            }
        };
        let (future, token) = future;
        let edge = crate::wait_graph::WaitEdge::enter(
            crate::wait_graph::WaitNode::current(),
            crate::wait_graph::WaitNode::Task(Arc::as_ptr(&token) as usize),
        )
        .map_err(|_| ModuleError::Import("recursive module import".into()))?;
        let result = edge
            .until(future)
            .await
            .map_err(|_| ModuleError::Import("recursive module wait".into()))
            .and_then(|result| result.map_err(ModuleError::Import));
        if result.is_err() {
            let removed = {
                let mut state = self.0.write().unwrap();
                if state.slots.get(&import_key).is_some_and(|slot| {
                    slot.loading
                        .as_ref()
                        .is_some_and(|(_, current)| Arc::ptr_eq(current, &token))
                }) {
                    state.slots.remove(&import_key)
                } else {
                    None
                }
            };
            drop(removed);
        }
        result
    }
    pub(super) fn sources(
        &self,
        roots: impl IntoIterator<Item = ModuleId>,
    ) -> Result<Vec<(ModuleId, SourceFiles)>, ModuleError> {
        let state = self.0.read().unwrap();
        let mut pending: Vec<_> = roots.into_iter().collect();
        let mut seen = BTreeSet::new();
        let mut files = Vec::new();
        while let Some(key) = pending.pop() {
            let key = state.canonical(&key);
            if !seen.insert(key.clone()) {
                continue;
            }
            let slot = state
                .slots
                .get(&key)
                .filter(|slot| slot.ready.is_some())
                .ok_or_else(|| ModuleError::NotFound(key.id.clone()))?;
            pending.extend(
                slot.ready
                    .as_ref()
                    .unwrap()
                    .snapshot
                    .dependencies
                    .iter()
                    .cloned(),
            );
            files.push((key, slot.sources.clone()));
        }
        Ok(files)
    }
    pub fn graph(&self) -> Vec<ModuleSnapshot> {
        self.0
            .read()
            .unwrap()
            .slots
            .values()
            .filter_map(|slot| slot.ready.as_ref().map(|module| module.snapshot.clone()))
            .collect()
    }
    pub fn affected(&self, changed: &[ModuleId]) -> Vec<ModuleId> {
        self.0.read().unwrap().affected(changed)
    }
    pub fn invalidate(&self, changed: &[ModuleId]) -> Vec<ModuleId> {
        let (affected, removed) = {
            let mut state = self.0.write().unwrap();
            let affected = state.affected(changed);
            let removed = affected
                .iter()
                .filter_map(|key| state.slots.remove(key))
                .collect::<Vec<_>>();
            (affected, removed)
        };
        drop(removed);
        affected
    }
}
