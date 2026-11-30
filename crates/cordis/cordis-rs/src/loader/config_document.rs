//! Source-aware configuration includes and conflict-checked persistence.
use super::{ConfigNode, ConfigTree, ConfigTreeError, ModuleRequest};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigInclude {
    pub id: String,
    pub file: PathBuf,
    #[serde(default)]
    pub disabled: bool,
}
#[derive(Clone)]
struct Source {
    tree: ConfigTree,
    saved: ConfigTree,
    bytes: Vec<u8>,
}
#[derive(Clone)]
struct Origin {
    file: PathBuf,
    id: String,
    prefix: String,
    include: bool,
    include_owner: Option<(PathBuf, String)>,
}
#[derive(Clone)]
pub struct ConfigDocument {
    root: PathBuf,
    memory: bool,
    sources: BTreeMap<PathBuf, Source>,
    targets: BTreeMap<(PathBuf, String), PathBuf>,
}
impl ConfigDocument {
    pub fn load(path: &Path) -> Result<Self, ConfigTreeError> {
        let root = path.canonicalize()?;
        let mut document = Self {
            root: root.clone(),
            memory: false,
            sources: BTreeMap::new(),
            targets: BTreeMap::new(),
        };
        document.read(&root, &mut BTreeSet::new())?;
        document.tree()?;
        Ok(document)
    }
    pub fn from_tree(tree: ConfigTree, base: PathBuf) -> Result<Self, ConfigTreeError> {
        tree.validate()?;
        let root = base.canonicalize()?.join(".cordis-memory.json");
        let mut document = Self {
            root: root.clone(),
            memory: true,
            sources: BTreeMap::from([(
                root.clone(),
                Source {
                    saved: tree.clone(),
                    tree,
                    bytes: Vec::new(),
                },
            )]),
            targets: BTreeMap::new(),
        };
        let includes = document.sources[&root].tree.includes.clone();
        for include in includes {
            let target = Self::include_path(&root, &include)?;
            document
                .targets
                .insert((root.clone(), include.id.clone()), target.clone());
            document.read(&target, &mut BTreeSet::from([root.clone()]))?;
        }
        document.tree()?;
        Ok(document)
    }
    fn include_path(source: &Path, include: &ConfigInclude) -> Result<PathBuf, ConfigTreeError> {
        Ok(source
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&include.file)
            .canonicalize()?)
    }
    fn read(&mut self, path: &Path, active: &mut BTreeSet<PathBuf>) -> Result<(), ConfigTreeError> {
        if !active.insert(path.to_owned()) {
            return Err(ConfigTreeError::Invalid(format!(
                "include cycle at {}",
                path.display()
            )));
        }
        if active.len() > 128 {
            return Err(ConfigTreeError::Invalid(
                "include nesting is too deep".into(),
            ));
        }
        if !self.sources.contains_key(path) {
            let bytes = std::fs::read(path)?;
            let tree: ConfigTree = serde_json::from_slice(&bytes).map_err(|error| {
                ConfigTreeError::Invalid(format!("{}: {error}", path.display()))
            })?;
            tree.validate().map_err(|error| {
                ConfigTreeError::Invalid(format!("{}: {error}", path.display()))
            })?;
            self.sources.insert(
                path.to_owned(),
                Source {
                    saved: tree.clone(),
                    tree,
                    bytes,
                },
            );
        }
        let includes = self.sources[path].tree.includes.clone();
        for include in includes {
            let target = Self::include_path(path, &include)?;
            self.targets
                .insert((path.to_owned(), include.id.clone()), target.clone());
            self.read(&target, active)?;
        }
        active.remove(path);
        Ok(())
    }
    fn expand(&self) -> Result<(ConfigTree, BTreeMap<String, Origin>), ConfigTreeError> {
        fn nodes(
            input: &[ConfigNode],
            prefix: &str,
            file: &Path,
            origins: &mut BTreeMap<String, Origin>,
        ) -> Vec<ConfigNode> {
            input
                .iter()
                .map(|node| {
                    let id = format!("{prefix}{}", node.id());
                    origins.insert(
                        id.clone(),
                        Origin {
                            file: file.into(),
                            id: node.id().into(),
                            prefix: prefix.into(),
                            include: false,
                            include_owner: None,
                        },
                    );
                    match node {
                        ConfigNode::Plugin {
                            module,
                            config,
                            disabled,
                            ..
                        } => ConfigNode::Plugin {
                            id,
                            module: module.clone(),
                            config: config.clone(),
                            disabled: *disabled,
                        },
                        ConfigNode::Group {
                            disabled, children, ..
                        } => ConfigNode::Group {
                            id,
                            disabled: *disabled,
                            children: nodes(children, prefix, file, origins),
                        },
                    }
                })
                .collect()
        }
        fn walk(
            document: &ConfigDocument,
            file: &Path,
            prefix: &str,
            active: &mut BTreeSet<PathBuf>,
            origins: &mut BTreeMap<String, Origin>,
        ) -> Result<Vec<ConfigNode>, ConfigTreeError> {
            if !active.insert(file.into()) {
                return Err(ConfigTreeError::Invalid(
                    "configuration include cycle".into(),
                ));
            }
            let source = document.sources.get(file).ok_or_else(|| {
                ConfigTreeError::Invalid(format!("unread include {}", file.display()))
            })?;
            let mut output = nodes(source.tree.root(), prefix, file, origins);
            for include in &source.tree.includes {
                let child_file = document
                    .targets
                    .get(&(file.to_owned(), include.id.clone()))
                    .cloned()
                    .ok_or_else(|| {
                        ConfigTreeError::Invalid(format!("unread include {}", include.id))
                    })?;
                let id = format!("{prefix}{}", include.id);
                let child_prefix = format!("{id}:");
                origins.insert(
                    id.clone(),
                    Origin {
                        file: child_file.clone(),
                        id: String::new(),
                        prefix: child_prefix.clone(),
                        include: true,
                        include_owner: Some((file.to_owned(), include.id.clone())),
                    },
                );
                output.push(ConfigNode::Group {
                    id,
                    disabled: include.disabled,
                    children: walk(document, &child_file, &child_prefix, active, origins)?,
                });
            }
            active.remove(file);
            Ok(output)
        }
        let mut origins = BTreeMap::new();
        let tree = ConfigTree {
            root: walk(self, &self.root, "", &mut BTreeSet::new(), &mut origins)?,
            ..Default::default()
        };
        tree.validate()?;
        Ok((tree, origins))
    }
    fn origin(&self, id: &str) -> Result<Origin, ConfigTreeError> {
        self.expand()?
            .1
            .remove(id)
            .ok_or_else(|| ConfigTreeError::Invalid(format!("missing entry {id}")))
    }
    pub fn tree(&self) -> Result<ConfigTree, ConfigTreeError> {
        Ok(self.expand()?.0)
    }
    pub fn source(&self, id: &str) -> Result<Option<PathBuf>, ConfigTreeError> {
        Ok(self.expand()?.1.get(id).map(|origin| origin.file.clone()))
    }
    pub fn module_request(&self, id: &str, module: &str) -> Result<ModuleRequest, ConfigTreeError> {
        let source = self
            .source(id)?
            .ok_or_else(|| ConfigTreeError::Invalid(format!("missing entry {id}")))?;
        let (namespace, module) = module.split_once("::").unwrap_or(("", module));
        Ok(ModuleRequest::new(module, source.parent().unwrap().into()).in_namespace(namespace))
    }
    pub fn dirty(&self) -> bool {
        self.sources
            .values()
            .any(|source| source.tree != source.saved)
    }
    pub fn changed(&self) -> Result<bool, ConfigTreeError> {
        for (path, source) in &self.sources {
            if self.memory && path == &self.root {
                continue;
            }
            if std::fs::read(path)? != source.bytes {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn refresh(&self) -> Result<Self, ConfigTreeError> {
        if self.dirty() {
            return Err(ConfigTreeError::Conflict("unsaved local edits".into()));
        }
        if self.memory {
            Self::from_tree(
                self.sources[&self.root].tree.clone(),
                self.root.parent().unwrap().into(),
            )
        } else {
            Self::load(&self.root)
        }
    }
    pub fn create(
        &mut self,
        parent: Option<&str>,
        position: usize,
        node: ConfigNode,
    ) -> Result<String, ConfigTreeError> {
        let origins = self.expand()?.1;
        let (file, local_parent, prefix) = match parent {
            None => (self.root.clone(), None, String::new()),
            Some(id) => {
                let origin = origins
                    .get(id)
                    .ok_or_else(|| ConfigTreeError::Invalid(format!("missing group {id}")))?;
                (
                    origin.file.clone(),
                    (!origin.include).then(|| origin.id.clone()),
                    origin.prefix.clone(),
                )
            }
        };
        let id = format!("{prefix}{}", node.id());
        let mut candidate = self.clone();
        candidate.sources.get_mut(&file).unwrap().tree.create(
            local_parent.as_deref(),
            position,
            node,
        )?;
        candidate.tree()?;
        *self = candidate;
        Ok(id)
    }
    pub fn replace(&mut self, id: &str, mut node: ConfigNode) -> Result<(), ConfigTreeError> {
        let origin = self.origin(id)?;
        if origin.include {
            return Err(ConfigTreeError::Invalid(
                "replace the included document instead of its include group".into(),
            ));
        }
        fn localize(node: &mut ConfigNode, prefix: &str) {
            match node {
                ConfigNode::Plugin { id, .. } => {
                    if let Some(local) = id.strip_prefix(prefix) {
                        *id = local.into();
                    }
                }
                ConfigNode::Group { id, children, .. } => {
                    if let Some(local) = id.strip_prefix(prefix) {
                        *id = local.into();
                    }
                    for node in children {
                        localize(node, prefix);
                    }
                }
            }
        }
        localize(&mut node, &origin.prefix);
        match &mut node {
            ConfigNode::Plugin { id, .. } | ConfigNode::Group { id, .. } => *id = origin.id.clone(),
        }
        let mut candidate = self.clone();
        candidate
            .sources
            .get_mut(&origin.file)
            .unwrap()
            .tree
            .replace(&origin.id, node)?;
        candidate.tree()?;
        *self = candidate;
        Ok(())
    }
    pub fn remove(&mut self, id: &str) -> Result<ConfigNode, ConfigTreeError> {
        let origin = self.origin(id)?;
        if origin.include {
            let removed = self.tree()?.store(id).unwrap().clone();
            let (owner, include) = origin.include_owner.unwrap();
            self.sources
                .get_mut(&owner)
                .unwrap()
                .tree
                .includes
                .retain(|item| item.id != include);
            let mut reachable: BTreeSet<_> = self
                .expand()?
                .1
                .into_values()
                .map(|origin| origin.file)
                .collect();
            reachable.insert(self.root.clone());
            self.sources.retain(|path, _| reachable.contains(path));
            return Ok(removed);
        }
        self.sources
            .get_mut(&origin.file)
            .unwrap()
            .tree
            .remove(&origin.id)
    }
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), ConfigTreeError> {
        let origin = self.origin(id)?;
        if let Some((owner, include)) = origin.include_owner {
            self.sources
                .get_mut(&owner)
                .unwrap()
                .tree
                .includes
                .iter_mut()
                .find(|item| item.id == include)
                .unwrap()
                .disabled = !enabled;
            return Ok(());
        }
        let tree = &mut self.sources.get_mut(&origin.file).unwrap().tree;
        let mut node = tree.store(&origin.id).unwrap().clone();
        match &mut node {
            ConfigNode::Plugin { disabled, .. } | ConfigNode::Group { disabled, .. } => {
                *disabled = !enabled
            }
        }
        tree.replace(&origin.id, node)
    }
    pub fn move_entry(
        &mut self,
        id: &str,
        parent: Option<&str>,
        position: usize,
    ) -> Result<String, ConfigTreeError> {
        if parent.is_some_and(|parent| parent == id) {
            return Err(ConfigTreeError::Invalid(
                "cannot move a group into itself".into(),
            ));
        }
        let old_source = self
            .source(id)?
            .ok_or_else(|| ConfigTreeError::Invalid(format!("missing entry {id}")))?;
        let mut candidate = self.clone();
        let mut node = candidate.remove(id)?;
        fn anchor(node: &mut ConfigNode, base: &Path) {
            match node {
                ConfigNode::Plugin { module, .. } => {
                    let (namespace, specifier) = module
                        .split_once("::")
                        .map_or((None, module.as_str()), |(namespace, specifier)| {
                            (Some(namespace), specifier)
                        });
                    if specifier.starts_with('.') {
                        let absolute = base.join(specifier).to_string_lossy().into_owned();
                        *module = namespace.map_or(absolute.clone(), |namespace| {
                            format!("{namespace}::{absolute}")
                        });
                    }
                }
                ConfigNode::Group { children, .. } => {
                    for child in children {
                        anchor(child, base);
                    }
                }
            }
        }
        anchor(&mut node, old_source.parent().unwrap());
        let id = candidate.create(parent, position, node)?;
        *self = candidate;
        Ok(id)
    }
    fn check_sources(&self) -> Result<(), ConfigTreeError> {
        for (path, source) in &self.sources {
            if self.memory && path == &self.root {
                continue;
            }
            if std::fs::read(path)? != source.bytes {
                return Err(ConfigTreeError::Conflict(path.display().to_string()));
            }
        }
        Ok(())
    }
    fn pending_writes(&self, include_root: bool) -> Result<Vec<Write>, ConfigTreeError> {
        self.sources
            .iter()
            .filter(|(path, source)| {
                (include_root || *path != &self.root) && source.tree != source.saved
            })
            .map(|(path, source)| {
                source.tree.validate()?;
                Ok((
                    path.clone(),
                    serde_json::to_vec_pretty(&source.tree)?,
                    Some(source.bytes.clone()),
                ))
            })
            .collect()
    }
    pub fn save(&mut self) -> Result<(), ConfigTreeError> {
        if self.memory {
            return Err(ConfigTreeError::Invalid(
                "an in-memory root has no persistence target; use save_as".into(),
            ));
        }
        let _locks = super::config_tree::lock_sources(self.sources.keys().map(PathBuf::as_path))?;
        self.check_sources()?;
        let changed = self.pending_writes(true)?;
        persist(&changed)?;
        for (path, bytes, _) in changed {
            let source = self.sources.get_mut(&path).unwrap();
            source.bytes = bytes;
            source.saved = source.tree.clone();
        }
        Ok(())
    }
    /// Save a new root and all pending include edits. Participating Cordis
    /// writers serialize validation and replacement; arbitrary external editors
    /// still require conflict handling on the next save.
    pub fn save_as(&self, path: &Path) -> Result<Self, ConfigTreeError> {
        let _locks = super::config_tree::lock_sources(
            self.sources.keys().map(PathBuf::as_path).chain([path]),
        )?;
        self.check_sources()?;
        if path.exists() {
            return Err(ConfigTreeError::Conflict(path.display().to_string()));
        }
        let mut tree = self.sources[&self.root].tree.clone();
        for include in &mut tree.includes {
            include.file = Self::include_path(&self.root, include)?;
        }
        tree.validate()?;
        let mut changed = self.pending_writes(false)?;
        changed.push((path.to_owned(), serde_json::to_vec_pretty(&tree)?, None));
        persist(&changed)?;
        match Self::load(path) {
            Ok(document) => Ok(document),
            Err(error) => {
                rollback(&changed)?;
                Err(error)
            }
        }
    }
}
type Write = (PathBuf, Vec<u8>, Option<Vec<u8>>);
fn rollback(writes: &[Write]) -> Result<(), ConfigTreeError> {
    for (path, _, original) in writes.iter().rev() {
        match original {
            Some(bytes) => super::config_tree::write_atomic(path, bytes)?,
            None => std::fs::remove_file(path)?,
        }
    }
    Ok(())
}
fn persist(writes: &[Write]) -> Result<(), ConfigTreeError> {
    for (position, (path, bytes, _)) in writes.iter().enumerate() {
        if let Err(error) = super::config_tree::write_atomic(path, bytes) {
            rollback(&writes[..position])?;
            return Err(error);
        }
    }
    Ok(())
}
