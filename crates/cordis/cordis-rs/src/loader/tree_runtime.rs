//! Serialized source-document edits and reconciliation with live native fibers.
use super::{
    config_tree::{OwnedLoader, owned_loader},
    *,
};
use crate::{
    PluginRunContext, Service,
    wait_graph::{WaitEdge, WaitNode},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Clone, Debug)]
pub struct TreeSnapshot {
    pub revision: u64,
    pub tree: ConfigTree,
    pub dirty: bool,
    pub last_error: Option<String>,
}
#[derive(Clone, Debug)]
pub struct ConfiguredEntry {
    pub options: ConfigNode,
    pub runtime: Option<LiveEntrySnapshot>,
}
struct Shared {
    snapshot: RwLock<TreeSnapshot>,
    closing: AtomicBool,
    owner: crate::FiberHandle,
    live: LiveLoader,
}
type Edit = Box<dyn FnOnce(&mut ConfigDocument) -> Result<(), ConfigTreeError> + Send>;
enum Action {
    Transfer {
        target: TreeLoader,
        revision: u64,
        id: String,
        parent: Option<String>,
        position: usize,
    },
    Apply(ConfigDocument),
    Edit(Edit),
    Refresh,
    Poll,
    Reload(Vec<ModuleId>),
    Save(Option<PathBuf>),
    Snapshot,
    Close,
}
struct Command {
    expected: Option<u64>,
    action: Action,
    reply: oneshot::Sender<Result<TreeSnapshot, ConfigTreeError>>,
}
#[derive(Clone)]
pub struct TreeLoader {
    shared: Arc<Shared>,
    commands: mpsc::UnboundedSender<Command>,
}
impl Service for TreeLoader {
    const NAME: &'static str = "cordis.loader.tree";
}
impl TreeLoader {
    pub async fn owned(
        parent: &PluginRunContext,
        modules: ModuleCatalog,
    ) -> Result<Self, ConfigTreeError> {
        let owner = owned_loader(parent).await?;
        let document = ConfigDocument::from_tree(ConfigTree::default(), std::env::current_dir()?)?;
        let shared = Arc::new(Shared {
            snapshot: RwLock::new(TreeSnapshot {
                revision: 0,
                tree: ConfigTree::default(),
                dirty: false,
                last_error: None,
            }),
            closing: AtomicBool::new(false),
            owner: owner.fiber.as_ref().unwrap().clone(),
            live: owner.live.clone(),
        });
        let (commands, receive) = mpsc::unbounded_channel();
        let worker = Worker {
            owner,
            document,
            modules,
            units: BTreeMap::new(),
            sources: Vec::new(),
            shared: shared.clone(),
        };
        parent.spawn_task(crate::execution::in_node(
            WaitNode::Task(Arc::as_ptr(&shared) as usize),
            worker.run(receive),
        ))?;
        Ok(Self { shared, commands })
    }
    pub fn snapshot(&self) -> TreeSnapshot {
        self.shared.snapshot.read().unwrap().clone()
    }
    pub fn root(&self) -> Vec<ConfigNode> {
        self.snapshot().tree.root().to_vec()
    }
    pub fn store(&self, id: &str) -> Option<ConfiguredEntry> {
        Some(ConfiguredEntry {
            options: self.shared.snapshot.read().unwrap().tree.store(id)?.clone(),
            runtime: self.shared.live.get(id),
        })
    }
    pub fn live(&self) -> LiveLoader {
        self.shared.live.clone()
    }
    async fn request(
        &self,
        expected: Option<u64>,
        action: Action,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        if self.shared.closing.load(Ordering::Acquire) && !matches!(action, Action::Close) {
            return Err(ConfigTreeError::Control(LiveLoaderError::Closing));
        }
        let edge = WaitEdge::enter(
            WaitNode::current(),
            WaitNode::Task(Arc::as_ptr(&self.shared) as usize),
        )
        .map_err(|_| ConfigTreeError::Invalid("recursive configuration mutation".into()))?;
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command {
                expected,
                action,
                reply,
            })
            .map_err(|_| ConfigTreeError::Control(LiveLoaderError::Closing))?;
        edge.until(response)
            .await
            .map_err(|_| ConfigTreeError::Invalid("recursive configuration wait".into()))?
            .map_err(|_| {
                ConfigTreeError::Invalid(
                    "configuration command outcome unknown; inspect snapshot".into(),
                )
            })?
    }
    pub async fn apply(
        &self,
        revision: u64,
        tree: ConfigTree,
        base: PathBuf,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(
            Some(revision),
            Action::Apply(ConfigDocument::from_tree(tree, base)?),
        )
        .await
    }
    pub async fn load(
        &self,
        revision: u64,
        path: PathBuf,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(Some(revision), Action::Apply(ConfigDocument::load(&path)?))
            .await
    }
    pub async fn create(
        &self,
        revision: u64,
        parent: Option<String>,
        position: usize,
        node: ConfigNode,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(
            Some(revision),
            Action::Edit(Box::new(move |document| {
                document
                    .create(parent.as_deref(), position, node)
                    .map(|_| ())
            })),
        )
        .await
    }
    pub async fn replace(
        &self,
        revision: u64,
        id: String,
        node: ConfigNode,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(
            Some(revision),
            Action::Edit(Box::new(move |document| document.replace(&id, node))),
        )
        .await
    }
    pub async fn set_enabled(
        &self,
        revision: u64,
        id: String,
        enabled: bool,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(
            Some(revision),
            Action::Edit(Box::new(move |document| document.set_enabled(&id, enabled))),
        )
        .await
    }
    pub async fn remove(&self, revision: u64, id: String) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(
            Some(revision),
            Action::Edit(Box::new(move |document| document.remove(&id).map(|_| ()))),
        )
        .await
    }
    pub async fn move_entry(
        &self,
        revision: u64,
        id: String,
        parent: Option<String>,
        position: usize,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(
            Some(revision),
            Action::Edit(Box::new(move |document| {
                document
                    .move_entry(&id, parent.as_deref(), position)
                    .map(|_| ())
            })),
        )
        .await
    }
    pub async fn transfer_to(
        &self,
        revision: u64,
        target: TreeLoader,
        target_revision: u64,
        id: String,
        parent: Option<String>,
        position: usize,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        if Arc::ptr_eq(&self.shared, &target.shared) {
            return self.move_entry(revision, id, parent, position).await;
        }
        self.request(
            Some(revision),
            Action::Transfer {
                target,
                revision: target_revision,
                id,
                parent,
                position,
            },
        )
        .await
    }
    pub async fn refresh(&self) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(None, Action::Refresh).await
    }
    pub async fn reload_modules(
        &self,
        changed: Vec<ModuleId>,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(None, Action::Reload(changed)).await
    }
    pub async fn save(
        &self,
        revision: u64,
        path: Option<PathBuf>,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(Some(revision), Action::Save(path)).await
    }
    pub async fn settle(&self) -> Result<TreeSnapshot, ConfigTreeError> {
        self.request(None, Action::Snapshot).await
    }
    pub fn watch(
        &self,
        parent: &PluginRunContext,
        interval: Duration,
    ) -> Result<crate::TaskHandle<()>, crate::GenerationClosed> {
        let loader = self.clone();
        parent.spawn_task(async move {
            let mut ticks = tokio::time::interval(interval.max(Duration::from_millis(1)));
            loop {
                ticks.tick().await;
                if loader.shared.closing.load(Ordering::Acquire) {
                    break;
                }
                let _ = loader.request(None, Action::Poll).await;
            }
        })
    }
    pub async fn close(&self) -> Result<TreeSnapshot, ConfigTreeError> {
        self.shared.closing.store(true, Ordering::Release);
        self.shared.owner.request_dispose(); // Interrupt an insert still waiting for apply.
        self.request(None, Action::Close).await
    }
}

#[derive(Clone)]
struct Unit {
    metadata: BTreeMap<String, super::EntryMetadata>,
    node: ConfigNode,
    modules: BTreeMap<String, Arc<ImportedModule>>,
}
enum PreparedNode {
    Group(String, LiveLocation, bool),
    Plugin(
        String,
        LiveLocation,
        bool,
        PreparedModule,
        Box<super::EntryMetadata>,
    ),
}
impl Unit {
    fn same(&self, other: &Self) -> bool {
        self.node == other.node
            && self.metadata == other.metadata
            && self.modules.len() == other.modules.len()
            && self.modules.iter().all(|(id, module)| {
                other
                    .modules
                    .get(id)
                    .is_some_and(|other| other.snapshot == module.snapshot)
            })
    }
    fn prepare(&self) -> Result<Vec<PreparedNode>, ConfigTreeError> {
        fn walk(
            node: &ConfigNode,
            location: LiveLocation,
            modules: &BTreeMap<String, Arc<ImportedModule>>,
            metadata: &BTreeMap<String, super::EntryMetadata>,
            out: &mut Vec<PreparedNode>,
        ) -> Result<(), ConfigTreeError> {
            match node {
                ConfigNode::Plugin {
                    id,
                    config,
                    disabled,
                    ..
                } => {
                    let prepared = modules[id]
                        .exports
                        .unwrap_exports()?
                        .prepare(config.clone())
                        .map_err(|error| {
                            ConfigTreeError::Invalid(format!("entry {id}: {error}"))
                        })?;
                    out.push(PreparedNode::Plugin(
                        id.clone(),
                        location,
                        !disabled,
                        prepared,
                        Box::new(metadata[id].clone()),
                    ));
                }
                ConfigNode::Group {
                    id,
                    disabled,
                    children,
                } => {
                    out.push(PreparedNode::Group(id.clone(), location, *disabled));
                    for (position, node) in children.iter().enumerate() {
                        walk(
                            node,
                            LiveLocation::in_group(id.clone()).at(position),
                            modules,
                            metadata,
                            out,
                        )?;
                    }
                }
            }
            Ok(())
        }
        let mut output = Vec::new();
        walk(
            &self.node,
            LiveLocation::root(),
            &self.modules,
            &self.metadata,
            &mut output,
        )?;
        Ok(output)
    }
}
type ModuleFiles = Vec<(PathBuf, Vec<u8>)>;
struct Worker {
    owner: OwnedLoader,
    document: ConfigDocument,
    modules: ModuleCatalog,
    units: BTreeMap<String, Unit>,
    sources: Vec<(ModuleId, ModuleFiles)>,
    shared: Arc<Shared>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
    }
}
impl Worker {
    async fn resolve(&self, document: &ConfigDocument) -> Result<Vec<Unit>, ConfigTreeError> {
        fn entries<'a>(node: &'a ConfigNode, output: &mut Vec<(&'a str, &'a str)>) {
            match node {
                ConfigNode::Plugin { id, module, .. } => output.push((id, module)),
                ConfigNode::Group { children, .. } => {
                    for node in children {
                        entries(node, output);
                    }
                }
            }
        }
        let tree = document.tree()?;
        let mut output = Vec::new();
        for node in tree.root() {
            let mut entry_names = Vec::new();
            entries(node, &mut entry_names);
            let mut modules = BTreeMap::new();
            let mut metadata = BTreeMap::new();
            for (id, name) in entry_names {
                let module = self
                    .modules
                    .import_from(document.module_request(id, name)?)
                    .await
                    .map_err(|error| {
                        ConfigTreeError::Invalid(format!(
                            "{} entry {id}: {error}",
                            document
                                .source(id)
                                .ok()
                                .flatten()
                                .unwrap_or_default()
                                .display()
                        ))
                    })?;
                metadata.insert(
                    id.into(),
                    super::EntryMetadata {
                        options: tree.store(id).expect("resolved entry").clone(),
                        source: document.source(id)?,
                        module: Some(module.snapshot.clone()),
                    },
                );
                modules.insert(id.into(), module);
            }
            output.push(Unit {
                metadata,
                node: node.clone(),
                modules,
            });
        }
        Ok(output)
    }
    async fn remove_unit(&self, id: &str) -> Result<(), ConfigTreeError> {
        if let Some(group) = self.owner.live.get_group(id) {
            let outcome = self.owner.live.remove_group(id, group.revision).await?;
            if let Some(error) = outcome.entries.into_iter().find_map(|entry| entry.error) {
                return Err(error.into());
            }
        } else if let Some(entry) = self.owner.live.get(id)
            && self
                .owner
                .live
                .remove(id, entry.revision)
                .await?
                .is_some_and(|report| !report.cleanup_failures.is_empty())
        {
            return Err(ConfigTreeError::Invalid(format!("cleanup failed for {id}")));
        }
        Ok(())
    }
    async fn install(&self, prepared: Vec<PreparedNode>) -> Result<(), ConfigTreeError> {
        for node in prepared {
            match node {
                PreparedNode::Group(id, location, disabled) => {
                    self.owner
                        .live
                        .insert_group(location, id, LiveGroupSpec::new().disabled(disabled))
                        .await?;
                }
                PreparedNode::Plugin(id, location, enabled, prepared, metadata) => {
                    let entry = prepared
                        .install(
                            &self.owner.live.with_entry_metadata(*metadata),
                            location,
                            id.clone(),
                            enabled,
                        )
                        .await?;
                    if entry
                        .fiber
                        .is_some_and(|fiber| fiber.state == crate::FiberState::Failed)
                    {
                        return Err(ConfigTreeError::Invalid(format!(
                            "entry {id} failed to start"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
    fn publish(&self, error: Option<String>) -> Result<TreeSnapshot, ConfigTreeError> {
        let mut snapshot = self.shared.snapshot.write().unwrap();
        snapshot.tree = self.document.tree()?;
        snapshot.dirty = self.document.dirty();
        snapshot.last_error = error;
        Ok(snapshot.clone())
    }
    async fn reconcile(
        &mut self,
        document: ConfigDocument,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        let next = self.resolve(&document).await?;
        let mut sources = Vec::new();
        for module in self.modules.graph() {
            let mut files = Vec::new();
            for path in [module.location.source, module.location.manifest]
                .into_iter()
                .flatten()
            {
                files.push((path.clone(), std::fs::read(path)?));
            }
            sources.push((module.location.key, files));
        }
        let mut changes = BTreeMap::new();
        for unit in &next {
            if self
                .units
                .get(unit.node.id())
                .is_none_or(|old| !old.same(unit))
            {
                changes.insert(unit.node.id().to_owned(), unit.prepare()?);
            }
        }
        let removed: Vec<_> = self
            .units
            .keys()
            .filter(|id| !next.iter().any(|unit| unit.node.id() == id.as_str()))
            .cloned()
            .collect();
        let mut touched: Vec<String> = removed.clone();
        touched.extend(changes.keys().cloned());
        let result = async {
            for id in &touched {
                self.remove_unit(id).await?;
            }
            for unit in &next {
                if let Some(prepared) = changes.remove(unit.node.id()) {
                    self.install(prepared).await?;
                }
            }
            for (position, unit) in next.iter().enumerate() {
                let location = LiveLocation::root().at(position);
                if let Some(group) = self.owner.live.get_group(unit.node.id()) {
                    let outcome = self
                        .owner
                        .live
                        .move_group(unit.node.id(), group.revision, location)
                        .await?;
                    if let Some(error) = outcome.entries.into_iter().find_map(|entry| entry.error) {
                        return Err(ConfigTreeError::Control(error));
                    }
                } else if let Some(entry) = self.owner.live.get(unit.node.id()) {
                    let outcome = self
                        .owner
                        .live
                        .move_entry(unit.node.id(), entry.revision, location)
                        .await?;
                    if let Some(error) = outcome.error {
                        return Err(ConfigTreeError::Control(error));
                    }
                }
            }
            Ok::<_, ConfigTreeError>(())
        }
        .await;
        if let Err(error) = result {
            let mut rollback_errors = Vec::new();
            for id in &touched {
                if let Err(error) = self.remove_unit(id).await {
                    rollback_errors.push(error.to_string());
                }
                if let Some(old) = self.units.get(id) {
                    match old.prepare() {
                        Ok(prepared) => {
                            if let Err(error) = self.install(prepared).await {
                                rollback_errors.push(error.to_string());
                            }
                        }
                        Err(error) => rollback_errors.push(error.to_string()),
                    }
                }
            }
            return Err(ConfigTreeError::Invalid(format!(
                "{error}; rollback errors: {rollback_errors:?}"
            )));
        }
        self.document = document;
        self.units = next
            .into_iter()
            .map(|unit| (unit.node.id().to_owned(), unit))
            .collect();
        self.sources = sources;
        {
            let mut snapshot = self.shared.snapshot.write().unwrap();
            snapshot.revision = snapshot
                .revision
                .checked_add(1)
                .expect("tree revision exhausted");
        }
        self.publish(None)
    }
    async fn execute(
        &mut self,
        expected: Option<u64>,
        action: Action,
    ) -> Result<TreeSnapshot, ConfigTreeError> {
        let revision = self.shared.snapshot.read().unwrap().revision;
        if expected.is_some_and(|expected| expected != revision) {
            return Err(ConfigTreeError::Conflict(format!(
                "expected tree revision {expected:?}, actual {revision}"
            )));
        }
        match action {
            Action::Transfer {
                target,
                revision,
                id,
                parent,
                position,
            } => {
                let original = self.document.clone();
                let mut document = self.document.clone();
                let local = document.remove(&id)?;
                let mut node = original.tree()?.store(&id).unwrap().clone();
                let prefix = id.strip_suffix(local.id()).unwrap_or("");
                let modules: BTreeMap<_, _> = self
                    .units
                    .values()
                    .flat_map(|unit| unit.modules.iter())
                    .collect();
                fn anchor(
                    node: &mut ConfigNode,
                    prefix: &str,
                    modules: &BTreeMap<&String, &Arc<ImportedModule>>,
                ) {
                    match node {
                        ConfigNode::Plugin { id, module, .. } => {
                            if let Some(imported) = modules.get(id) {
                                let key = &imported.snapshot.location.key;
                                *module = if key.namespace.is_empty() {
                                    key.id.clone()
                                } else {
                                    format!("{}::{}", key.namespace, key.id)
                                };
                            }
                            if let Some(local) = id.strip_prefix(prefix) {
                                *id = local.into();
                            }
                        }
                        ConfigNode::Group { id, children, .. } => {
                            if let Some(local) = id.strip_prefix(prefix) {
                                *id = local.into();
                            }
                            for child in children {
                                anchor(child, prefix, modules);
                            }
                        }
                    }
                }
                anchor(&mut node, prefix, &modules);
                self.reconcile(document).await?;
                if let Err(error) = target.create(revision, parent, position, node).await {
                    return match self.reconcile(original).await {
                        Ok(_) => Err(error),
                        Err(rollback) => Err(ConfigTreeError::Invalid(format!(
                            "transfer failed: {error}; restore failed: {rollback}"
                        ))),
                    };
                }
                self.publish(None)
            }
            Action::Apply(document) => self.reconcile(document).await,
            Action::Edit(edit) => {
                let mut document = self.document.clone();
                edit(&mut document)?;
                self.reconcile(document).await
            }
            Action::Refresh => {
                let document = if self.document.changed()? {
                    self.document.refresh()?
                } else {
                    self.document.clone()
                };
                self.reconcile(document).await
            }
            Action::Reload(changed) => {
                self.modules.invalidate(&changed);
                self.reconcile(self.document.clone()).await
            }
            Action::Poll => {
                let mut changed = Vec::new();
                for (key, files) in &self.sources {
                    for (path, bytes) in files {
                        if std::fs::read(path)? != *bytes {
                            changed.push(key.clone());
                            break;
                        }
                    }
                }
                if self.document.changed()? {
                    if !changed.is_empty() {
                        self.modules.invalidate(&changed);
                    }
                    self.reconcile(self.document.refresh()?).await
                } else if !changed.is_empty() {
                    self.modules.invalidate(&changed);
                    self.reconcile(self.document.clone()).await
                } else {
                    self.publish(None)
                }
            }
            Action::Save(path) => {
                if let Some(path) = path {
                    self.document = self.document.save_as(&path)?;
                } else {
                    self.document.save()?;
                }
                self.publish(None)
            }
            Action::Snapshot => {
                self.owner.live.settle().await?;
                self.publish(None)
            }
            Action::Close => {
                if let Some(owner) = &self.owner.fiber {
                    let report = owner
                        .dispose()
                        .await
                        .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?;
                    if !report.cleanup_failures.is_empty() {
                        return Err(ConfigTreeError::Invalid(
                            "configuration cleanup failed".into(),
                        ));
                    }
                }
                self.publish(None)
            }
        }
    }
    async fn run(mut self, mut receive: mpsc::UnboundedReceiver<Command>) {
        while let Some(command) = receive.recv().await {
            let close = matches!(command.action, Action::Close);
            let result = self.execute(command.expected, command.action).await;
            if let Err(error) = &result {
                let _ = self.publish(Some(error.to_string()));
            }
            let _ = command.reply.send(result);
            if close {
                break;
            }
        }
    }
}

type Transform =
    dyn Fn(&crate::Context, &ConfigTree) -> Result<ConfigTree, ConfigTreeError> + Send + Sync;
/// Recompute conditions/configuration whenever declared service dependencies
/// change. All resources remain children of the actual plugin generation.
pub struct ConfigTreePlugin {
    modules: ModuleCatalog,
    dependencies: crate::InjectSpec,
    transform: Arc<Transform>,
}
impl ConfigTreePlugin {
    pub fn new<F>(modules: ModuleCatalog, dependencies: crate::InjectSpec, transform: F) -> Self
    where
        F: Fn(&crate::Context, &ConfigTree) -> Result<ConfigTree, ConfigTreeError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            modules,
            dependencies,
            transform: Arc::new(transform),
        }
    }
}
impl crate::Plugin for ConfigTreePlugin {
    type Config = ConfigTree;
    type Input = ConfigTree;
    type PrepareError = ConfigTreeError;
    type ApplyError = ConfigTreeError;
    fn name(&self) -> &str {
        "configured-loader"
    }
    fn prepare(&self, tree: ConfigTree) -> Result<ConfigTree, ConfigTreeError> {
        tree.validate()?;
        Ok(tree)
    }
    fn inject(&self, _: &ConfigTree) -> crate::InjectSpec {
        self.dependencies.clone()
    }
    async fn apply(
        &self,
        scope: PluginRunContext,
        input: &ConfigTree,
    ) -> Result<(), ConfigTreeError> {
        // Subscribe before the first transform: value refreshes can arrive while
        // resolving modules or awaiting an initial child apply. Event listeners
        // are staged until this generation commits and cannot cover that window.
        let bound = scope.context().bind(&self.dependencies);
        let mut changes = scope.context().watch_service_changes(&bound);
        let tree = (self.transform)(scope.context(), input)?;
        let loader = TreeLoader::owned(&scope, self.modules.clone()).await?;
        let base = scope
            .base_url()
            .map(PathBuf::from)
            .unwrap_or(std::env::current_dir()?);
        loader.apply(0, tree, base.clone()).await?;
        let transform = self.transform.clone();
        let input = input.clone();
        let context = scope.context().clone();
        let controlled = loader.clone();
        let refresh = move || {
            let transform = transform.clone();
            let input = input.clone();
            let context = context.clone();
            let controlled = controlled.clone();
            let base = base.clone();
            async move {
                let tree = crate::panic_boundary::run(|| transform(&context, &input)).map_err(
                    |_| ConfigTreeError::Invalid("configuration transform panicked".into()),
                )??;
                // A set and its following refresh can describe the same target.
                if controlled.snapshot().tree != tree {
                    let document = ConfigDocument::from_tree(tree, base)?;
                    controlled.request(None, Action::Apply(document)).await?;
                }
                Ok::<_, ConfigTreeError>(())
            }
        };
        let observations = scope.context().inner.observations.clone();
        scope.spawn_task(async move {
            while changes.changed().await {
                if let Err(error) = refresh().await {
                    observations.log(
                        crate::LogLevel::Error,
                        "configured-loader",
                        error.to_string(),
                    );
                }
            }
        })?;
        scope
            .publish(Arc::new(loader.live()))
            .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?;
        scope
            .publish(Arc::new(loader))
            .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?;
        Ok(())
    }
}
