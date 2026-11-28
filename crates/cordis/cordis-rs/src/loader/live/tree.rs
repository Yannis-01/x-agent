//! Loading groups describe placement and desired state; native fibers own execution.
use super::super::ServicePlacement;
use super::*;
use crate::Context;
use std::collections::HashSet;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LiveNode {
    Group(Arc<str>),
    Entry(Arc<str>),
}
impl LiveNode {
    pub(super) fn key(&self) -> &Arc<str> {
        match self {
            Self::Group(key) | Self::Entry(key) => key,
        }
    }
}

/// A destination in this controller. An oversized position appends to its siblings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveLocation {
    pub parent: Option<Arc<str>>,
    pub position: usize,
}
impl LiveLocation {
    pub fn root() -> Self {
        Self {
            parent: None,
            position: usize::MAX,
        }
    }
    pub fn in_group(key: impl Into<Arc<str>>) -> Self {
        Self {
            parent: Some(key.into()),
            position: usize::MAX,
        }
    }
    pub fn at(mut self, position: usize) -> Self {
        self.position = position;
        self
    }
}

/// Typed group options. Changing placement restarts affected native plugins.
#[derive(Clone)]
pub struct LiveGroupSpec {
    disabled: bool,
    scoped: bool,
    placements: Vec<ServicePlacement>,
}
impl Default for LiveGroupSpec {
    fn default() -> Self {
        Self::new()
    }
}
impl LiveGroupSpec {
    pub fn new() -> Self {
        Self {
            disabled: false,
            scoped: false,
            placements: Vec::new(),
        }
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn scoped(mut self) -> Self {
        self.scoped = true;
        self
    }
    pub fn place(mut self, placement: ServicePlacement) -> Self {
        self.placements.push(placement);
        self
    }
    fn view(&self, parent: &Context) -> Result<Context, LiveLoaderError> {
        let mut names = HashSet::new();
        for placement in &self.placements {
            if !names.insert(placement.service_name) {
                return Err(LiveLoaderError::DuplicatePlacement(placement.service_name));
            }
        }
        let mut context = if self.scoped {
            parent.with_child_event_scope()
        } else {
            parent.clone()
        };
        for placement in &self.placements {
            context = (placement.apply)(context)?;
        }
        Ok(context)
    }
}

#[derive(Clone, Debug)]
pub struct LiveGroupSnapshot {
    pub key: Arc<str>,
    pub revision: u64,
    pub parent: Option<Arc<str>>,
    pub enabled: bool,
    pub effective_enabled: bool,
    pub children: Vec<LiveNode>,
}

/// Inspect both error and cleanup failures; group changes are not a transaction.
#[must_use]
#[derive(Debug)]
pub struct LiveEntryResult {
    pub entry: LiveEntrySnapshot,
    pub cleanup: Option<DisposeReport>,
    pub error: Option<LiveLoaderError>,
}

#[must_use]
#[derive(Debug)]
pub struct LiveGroupOutcome {
    pub group: LiveGroupSnapshot,
    pub entries: Vec<LiveEntryResult>,
    pub removed: bool,
}

pub(super) struct Group {
    pub snapshot: LiveGroupSnapshot,
    spec: LiveGroupSpec,
    context: Context,
}
pub(super) struct Tree {
    root: Context,
    pub roots: Vec<LiveNode>,
    pub groups: BTreeMap<Arc<str>, Group>,
    revisions: Arc<AtomicU64>,
}
impl Tree {
    pub fn new(root: Context, revisions: Arc<AtomicU64>) -> Self {
        Self {
            root,
            roots: Vec::new(),
            groups: BTreeMap::new(),
            revisions,
        }
    }
    pub fn context(&self, parent: Option<&str>) -> Result<&Context, LiveLoaderError> {
        Ok(match parent {
            Some(key) => &self.group(key)?.context,
            None => &self.root,
        })
    }
    pub fn enabled(&self, parent: Option<&str>) -> Result<bool, LiveLoaderError> {
        Ok(match parent {
            Some(key) => self.group(key)?.snapshot.effective_enabled,
            None => true,
        })
    }
    pub fn group(&self, key: &str) -> Result<&Group, LiveLoaderError> {
        self.groups
            .get(key)
            .ok_or_else(|| LiveLoaderError::MissingGroup(key.into()))
    }
    fn children_mut(&mut self, parent: Option<&str>) -> &mut Vec<LiveNode> {
        match parent {
            Some(key) => {
                &mut self
                    .groups
                    .get_mut(key)
                    .expect("validated parent")
                    .snapshot
                    .children
            }
            None => &mut self.roots,
        }
    }
    fn touch(&mut self, parent: Option<&str>) {
        if let Some(key) = parent {
            self.groups
                .get_mut(key)
                .expect("existing parent")
                .snapshot
                .revision = next_revision(&self.revisions);
        }
    }
    pub fn insert_node(&mut self, node: LiveNode, location: &LiveLocation) {
        let children = self.children_mut(location.parent.as_deref());
        children.insert(location.position.min(children.len()), node);
        self.touch(location.parent.as_deref());
    }
    pub fn unlink(&mut self, key: &str, parent: Option<&str>) {
        self.children_mut(parent)
            .retain(|node| node.key().as_ref() != key);
        self.touch(parent);
    }
    pub fn create(
        &mut self,
        key: Arc<str>,
        location: LiveLocation,
        spec: LiveGroupSpec,
    ) -> Result<LiveGroupSnapshot, LiveLoaderError> {
        if key.trim().is_empty() {
            return Err(LiveLoaderError::InvalidKey);
        }
        if self.groups.contains_key(&key) {
            return Err(LiveLoaderError::Duplicate(key));
        }
        let context = spec.view(self.context(location.parent.as_deref())?)?;
        let effective_enabled = !spec.disabled && self.enabled(location.parent.as_deref())?;
        let snapshot = LiveGroupSnapshot {
            key: key.clone(),
            revision: next_revision(&self.revisions),
            parent: location.parent.clone(),
            enabled: !spec.disabled,
            effective_enabled,
            children: Vec::new(),
        };
        self.groups.insert(
            key.clone(),
            Group {
                snapshot: snapshot.clone(),
                spec,
                context,
            },
        );
        self.insert_node(LiveNode::Group(key), &location);
        Ok(snapshot)
    }
    pub fn nodes(&self, key: &str) -> Result<Vec<LiveNode>, LiveLoaderError> {
        let mut result = Vec::new();
        let mut pending = vec![LiveNode::Group(self.group(key)?.snapshot.key.clone())];
        while let Some(node) = pending.pop() {
            if let LiveNode::Group(key) = &node {
                pending.extend(self.groups[key].snapshot.children.iter().rev().cloned());
            }
            result.push(node);
        }
        Ok(result)
    }
    pub fn entries(&self, key: &str) -> Result<Vec<Arc<str>>, LiveLoaderError> {
        Ok(self
            .nodes(key)?
            .into_iter()
            .filter_map(|node| match node {
                LiveNode::Entry(key) => Some(key),
                _ => None,
            })
            .collect())
    }
    fn set_effective(&mut self, key: &str) -> Result<(), LiveLoaderError> {
        for node in self.nodes(key)? {
            if let LiveNode::Group(key) = node {
                let group = &self.groups[&key];
                let effective =
                    !group.spec.disabled && self.enabled(group.snapshot.parent.as_deref())?;
                let group = self.groups.get_mut(&key).unwrap();
                group.snapshot.effective_enabled = effective;
                group.snapshot.enabled = !group.spec.disabled;
                group.snapshot.revision = next_revision(&self.revisions);
            }
        }
        Ok(())
    }
    pub fn set_enabled(
        &mut self,
        key: &str,
        revision: u64,
        enabled: bool,
    ) -> Result<(), LiveLoaderError> {
        check_revision(self.group(key)?.snapshot.revision, revision)?;
        self.groups.get_mut(key).unwrap().spec.disabled = !enabled;
        self.set_effective(key)
    }
    pub fn rebase(
        &mut self,
        key: &str,
        revision: u64,
        destination: Option<LiveLocation>,
        spec: Option<LiveGroupSpec>,
    ) -> Result<bool, LiveLoaderError> {
        let group = self.group(key)?;
        check_revision(group.snapshot.revision, revision)?;
        let parent = destination
            .as_ref()
            .map(|location| location.parent.clone())
            .unwrap_or_else(|| group.snapshot.parent.clone());
        self.context(parent.as_deref())?;
        let mut ancestor = parent.as_deref();
        while let Some(at) = ancestor {
            if at == key {
                return Err(LiveLoaderError::GroupCycle);
            }
            ancestor = self.group(at)?.snapshot.parent.as_deref();
        }
        if spec.is_none()
            && let Some(location) = &destination
            && location.parent == group.snapshot.parent
        {
            let parent = location.parent.clone();
            self.unlink(key, parent.as_deref());
            self.insert_node(LiveNode::Group(key.into()), location);
            self.groups.get_mut(key).unwrap().snapshot.revision = next_revision(&self.revisions);
            return Ok(false);
        }
        // All inherited views are checked before changing the visible tree.
        let mut contexts: BTreeMap<Arc<str>, Context> = BTreeMap::new();
        for node in self.nodes(key)? {
            if let LiveNode::Group(current) = node {
                let record = &self.groups[&current];
                let base = if current.as_ref() == key {
                    self.context(parent.as_deref())?
                } else {
                    contexts
                        .get(record.snapshot.parent.as_ref().unwrap())
                        .expect("preorder parent")
                };
                let options = if current.as_ref() == key {
                    spec.as_ref().unwrap_or(&record.spec)
                } else {
                    &record.spec
                };
                let context = options.view(base)?;
                contexts.insert(current, context);
            }
        }
        if let Some(location) = destination {
            let old = self.groups[key].snapshot.parent.clone();
            self.unlink(key, old.as_deref());
            self.insert_node(LiveNode::Group(key.into()), &location);
            self.groups.get_mut(key).unwrap().snapshot.parent = location.parent;
        }
        if let Some(spec) = spec {
            self.groups.get_mut(key).unwrap().spec = spec;
        }
        for (key, context) in contexts {
            self.groups.get_mut(&key).unwrap().context = context;
        }
        self.set_effective(key)?;
        Ok(true)
    }
    pub fn remove(&mut self, key: &str) -> Result<(), LiveLoaderError> {
        let parent = self.group(key)?.snapshot.parent.clone();
        let nodes = self.nodes(key)?;
        self.unlink(key, parent.as_deref());
        for node in nodes.into_iter().rev() {
            if let LiveNode::Group(key) = node {
                self.groups.remove(&key);
            }
        }
        Ok(())
    }
    pub fn clear(&mut self) {
        self.roots.clear();
        self.groups.clear();
    }
}
