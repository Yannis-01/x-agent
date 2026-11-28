//! Serializable desired configuration, separate from live execution snapshots.
use super::{LiveGroupSpec, LiveLoader, LiveLocation, ModuleCatalog, ModuleError, PreparedModule};
use crate::{GenerationClosed, PluginRunContext};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

struct TreeOwner(std::sync::Mutex<Option<tokio::sync::oneshot::Sender<LiveLoader>>>);
impl crate::Plugin for TreeOwner {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = GenerationClosed;
    fn name(&self) -> &str {
        "config-tree-owner"
    }
    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }
    fn inject(&self, _: &()) -> crate::InjectSpec {
        crate::InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, _: &()) -> Result<(), GenerationClosed> {
        let live = LiveLoader::owned(&scope)?;
        if let Some(send) = self.0.lock().unwrap().take() {
            let _ = send.send(live);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfigNode {
    Plugin {
        id: String,
        module: String,
        config: Value,
        #[serde(default)]
        disabled: bool,
    },
    Group {
        id: String,
        #[serde(default)]
        disabled: bool,
        children: Vec<ConfigNode>,
    },
}
impl ConfigNode {
    pub fn id(&self) -> &str {
        match self {
            Self::Plugin { id, .. } | Self::Group { id, .. } => id,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigTreeError {
    #[error("invalid configuration tree: {0}")]
    Invalid(String),
    #[error("configuration changed outside this document: {0}")]
    Conflict(String),
    #[error(transparent)]
    Module(#[from] ModuleError),
    #[error(transparent)]
    Control(#[from] super::LiveLoaderError),
    #[error(transparent)]
    Closed(#[from] GenerationClosed),
    #[error(transparent)]
    Mount(#[from] crate::MountError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Versioned raw input tree. Edits change desired configuration; apply creates a
/// new parent-owned controller. Runtime status is deliberately never serialized.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigTree {
    pub(super) version: u32,
    pub(super) root: Vec<ConfigNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) includes: Vec<super::ConfigInclude>,
}
impl Default for ConfigTree {
    fn default() -> Self {
        Self {
            version: 1,
            root: Vec::new(),
            includes: Vec::new(),
        }
    }
}
impl ConfigTree {
    pub fn include(&mut self, include: super::ConfigInclude) -> Result<(), ConfigTreeError> {
        let mut candidate = self.clone();
        candidate.includes.push(include);
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
    pub fn includes(&self) -> &[super::ConfigInclude] {
        &self.includes
    }
    pub fn root(&self) -> &[ConfigNode] {
        &self.root
    }
    pub fn store(&self, id: &str) -> Option<&ConfigNode> {
        fn find<'a>(nodes: &'a [ConfigNode], id: &str) -> Option<&'a ConfigNode> {
            for node in nodes {
                if node.id() == id {
                    return Some(node);
                }
                if let ConfigNode::Group { children, .. } = node
                    && let Some(node) = find(children, id)
                {
                    return Some(node);
                }
            }
            None
        }
        find(&self.root, id)
    }
    fn children_mut(
        &mut self,
        parent: Option<&str>,
    ) -> Result<&mut Vec<ConfigNode>, ConfigTreeError> {
        fn find<'a>(nodes: &'a mut [ConfigNode], id: &str) -> Option<&'a mut Vec<ConfigNode>> {
            for node in nodes {
                if let ConfigNode::Group {
                    id: key, children, ..
                } = node
                {
                    if key == id {
                        return Some(children);
                    }
                    if let Some(found) = find(children, id) {
                        return Some(found);
                    }
                }
            }
            None
        }
        match parent {
            None => Ok(&mut self.root),
            Some(id) => find(&mut self.root, id)
                .ok_or_else(|| ConfigTreeError::Invalid(format!("missing group {id}"))),
        }
    }
    pub fn create(
        &mut self,
        parent: Option<&str>,
        position: usize,
        node: ConfigNode,
    ) -> Result<(), ConfigTreeError> {
        let mut candidate = self.clone();
        let nodes = candidate.children_mut(parent)?;
        nodes.insert(position.min(nodes.len()), node);
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
    pub fn remove(&mut self, id: &str) -> Result<ConfigNode, ConfigTreeError> {
        fn remove(nodes: &mut Vec<ConfigNode>, id: &str) -> Option<ConfigNode> {
            if let Some(index) = nodes.iter().position(|node| node.id() == id) {
                return Some(nodes.remove(index));
            }
            for node in nodes {
                if let ConfigNode::Group { children, .. } = node
                    && let Some(removed) = remove(children, id)
                {
                    return Some(removed);
                }
            }
            None
        }
        remove(&mut self.root, id)
            .ok_or_else(|| ConfigTreeError::Invalid(format!("missing entry {id}")))
    }
    pub fn replace(&mut self, id: &str, node: ConfigNode) -> Result<(), ConfigTreeError> {
        fn replace(nodes: &mut [ConfigNode], id: &str, replacement: &ConfigNode) -> bool {
            for node in nodes {
                if node.id() == id {
                    *node = replacement.clone();
                    return true;
                }
                if let ConfigNode::Group { children, .. } = node
                    && replace(children, id, replacement)
                {
                    return true;
                }
            }
            false
        }
        if id != node.id() {
            return Err(ConfigTreeError::Invalid(
                "replacement must retain id".into(),
            ));
        }
        let mut candidate = self.clone();
        if !replace(&mut candidate.root, id, &node) {
            return Err(ConfigTreeError::Invalid(format!("missing entry {id}")));
        }
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
    pub(super) fn validate(&self) -> Result<(), ConfigTreeError> {
        fn walk(
            nodes: &[ConfigNode],
            ids: &mut HashSet<String>,
            depth: usize,
        ) -> Result<(), ConfigTreeError> {
            if depth > 128 {
                return Err(ConfigTreeError::Invalid("tree is too deep".into()));
            }
            for node in nodes {
                if node.id().trim().is_empty() || !ids.insert(node.id().into()) {
                    return Err(ConfigTreeError::Invalid(format!(
                        "invalid or duplicate id {}",
                        node.id()
                    )));
                }
                match node {
                    ConfigNode::Plugin { module, .. } if module.trim().is_empty() => {
                        return Err(ConfigTreeError::Invalid("empty module name".into()));
                    }
                    ConfigNode::Group { children, .. } => walk(children, ids, depth + 1)?,
                    _ => (),
                }
            }
            Ok(())
        }
        if self.version != 1 {
            return Err(ConfigTreeError::Invalid(format!(
                "unsupported version {}",
                self.version
            )));
        }
        let mut ids = HashSet::new();
        walk(&self.root, &mut ids, 0)?;
        for include in &self.includes {
            if include.id.trim().is_empty()
                || include.file.as_os_str().is_empty()
                || !ids.insert(include.id.clone())
            {
                return Err(ConfigTreeError::Invalid(format!(
                    "invalid or duplicate include {}",
                    include.id
                )));
            }
        }
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self, ConfigTreeError> {
        let tree: Self = serde_json::from_slice(&fs::read(path)?)?;
        tree.validate()?;
        Ok(tree)
    }
    /// Write in the same directory, flush, then rename. Failed writes leave the
    /// previous file intact; callers choose when to save desired changes.
    pub fn save(&self, path: &Path) -> Result<(), ConfigTreeError> {
        self.validate()?;
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }
    pub async fn apply(
        &self,
        parent: &PluginRunContext,
        modules: &ModuleCatalog,
    ) -> Result<LiveLoader, ConfigTreeError> {
        if !self.includes.is_empty() {
            let base = parent
                .base_url()
                .map(std::path::PathBuf::from)
                .unwrap_or(std::env::current_dir()?);
            let tree = super::ConfigDocument::from_tree(self.clone(), base)?.tree()?;
            return Box::pin(tree.apply(parent, modules)).await;
        }
        enum PreparedNode {
            Group(String, bool, LiveLocation),
            Plugin(String, bool, LiveLocation, PreparedModule),
        }
        fn prepare(
            nodes: &[ConfigNode],
            location: LiveLocation,
            modules: &ModuleCatalog,
            out: &mut Vec<PreparedNode>,
        ) -> Result<(), ConfigTreeError> {
            for node in nodes {
                match node {
                    ConfigNode::Plugin {
                        id,
                        module,
                        config,
                        disabled,
                    } => {
                        let prepared = modules
                            .import(module)?
                            .unwrap_exports()?
                            .prepare(config.clone())?;
                        out.push(PreparedNode::Plugin(
                            id.clone(),
                            !disabled,
                            location.clone(),
                            prepared,
                        ));
                    }
                    ConfigNode::Group {
                        id,
                        disabled,
                        children,
                    } => {
                        out.push(PreparedNode::Group(id.clone(), *disabled, location.clone()));
                        prepare(children, LiveLocation::in_group(id.clone()), modules, out)?;
                    }
                }
            }
            Ok(())
        }
        self.validate()?;
        let mut prepared = Vec::new();
        prepare(&self.root, LiveLocation::root(), modules, &mut prepared)?;
        let mut ownership = owned_loader(parent).await?;
        let live = ownership.live.clone();
        let result = async {
            for node in prepared {
                match node {
                    PreparedNode::Group(id, disabled, location) => {
                        live.insert_group(location, id, LiveGroupSpec::new().disabled(disabled))
                            .await?;
                    }
                    PreparedNode::Plugin(id, enabled, location, module) => {
                        let loader = live.with_entry_metadata(super::EntryMetadata {
                            options: self.store(&id).expect("prepared entry").clone(),
                            source: None,
                            module: None,
                        });
                        module.install(&loader, location, id, enabled).await?;
                    }
                }
            }
            Ok::<_, ConfigTreeError>(())
        }
        .await;
        if let Err(error) = result {
            let _ = ownership.fiber.as_ref().unwrap().dispose().await;
            return Err(error);
        }
        ownership.fiber = None;
        Ok(live)
    }
}

pub(super) fn write_atomic(path: &Path, data: &[u8]) -> Result<(), ConfigTreeError> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let temporary = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            ".cordis-config-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> Result<(), std::io::Error> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result?;
    Ok(())
}

pub(super) struct OwnedLoader {
    pub fiber: Option<crate::FiberHandle>,
    pub live: LiveLoader,
    executor: tokio::runtime::Handle,
}
impl Drop for OwnedLoader {
    fn drop(&mut self) {
        if let Some(owner) = self.fiber.take() {
            owner.request_dispose();
            self.executor.spawn(crate::execution::detached(async move {
                let _ = owner.dispose().await;
            }));
        }
    }
}
pub(super) async fn owned_loader(
    parent: &PluginRunContext,
) -> Result<OwnedLoader, ConfigTreeError> {
    let (send, receive) = tokio::sync::oneshot::channel();
    let owner = parent
        .mount(
            crate::PreparedPlugin::prepare(TreeOwner(std::sync::Mutex::new(Some(send))), ())
                .map_err(|error| ConfigTreeError::Invalid(error.to_string()))?,
        )
        .await?;
    struct Guard(Option<crate::FiberHandle>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(owner) = &self.0 {
                owner.request_dispose();
            }
        }
    }
    let mut guard = Guard(Some(owner.clone()));
    let state = owner.state();
    if state.state != crate::FiberState::Active {
        return Err(ConfigTreeError::Invalid(format!(
            "configuration owner did not start: {:?}",
            state.failure
        )));
    }
    let live = receive.await.map_err(|_| {
        ConfigTreeError::Invalid("configuration owner closed before handing off its loader".into())
    })?;
    guard.0 = None;
    Ok(OwnedLoader {
        fiber: Some(owner),
        live,
        executor: parent.inner.executor.clone(),
    })
}
