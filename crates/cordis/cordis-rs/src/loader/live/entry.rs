//! Loader identity is available before apply, and never owns a Fiber or controller.
use super::super::{ConfigNode, ModuleSnapshot};
use super::*;
use std::{fmt, path::PathBuf, sync::Weak};

/// Original configuration and module provenance, independent of prepared input.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryMetadata {
    pub options: ConfigNode,
    pub source: Option<PathBuf>,
    pub module: Option<ModuleSnapshot>,
}

struct Identity {
    key: Arc<str>,
    id: Arc<str>,
    controller: Weak<Shared>,
    metadata: Option<Arc<EntryMetadata>>,
    root: RwLock<Weak<crate::lifecycle::Fiber>>,
}

/// A configured entry shared by its root plugin and ordinary child plugins.
/// Equality is entry identity, not a key which another controller may reuse.
#[derive(Clone)]
pub struct LoaderEntry(Arc<Identity>);
// A caller can store a LoaderEntry as ordinary application data; only this
// private binding participates in framework inheritance and root admission.
#[derive(Clone)]
pub(crate) struct EntryBinding(pub(crate) LoaderEntry);
impl PartialEq for LoaderEntry {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for LoaderEntry {}
impl fmt::Debug for LoaderEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoaderEntry")
            .field("id", &self.0.id)
            .field("key", &self.0.key)
            .finish()
    }
}
impl LoaderEntry {
    pub(super) fn context(&self, context: &crate::Context) -> crate::Context {
        let entry = self.clone();
        context
            .with_extension(EntryBinding(self.clone()))
            .with_extension(crate::lifecycle::AdmissionCallback(Arc::new(
                move |fiber| {
                    if fiber
                        .parent_context()
                        .fiber()
                        .and_then(|parent| parent.entry())
                        .as_ref()
                        != Some(&entry)
                    {
                        entry.bind_root(fiber.downgrade());
                    }
                },
            )))
    }
    pub(super) fn new(
        shared: &Arc<Shared>,
        key: Arc<str>,
        parent: &PluginRunContext,
        metadata: Option<Arc<EntryMetadata>>,
    ) -> Self {
        let owner = parent.fiber().and_then(|fiber| fiber.entry());
        let id = owner
            .map(|owner| Arc::from(format!("{}:{key}", owner.id())))
            .unwrap_or_else(|| key.clone());
        Self(Arc::new(Identity {
            key,
            id,
            controller: Arc::downgrade(shared),
            metadata,
            root: RwLock::new(Weak::new()),
        }))
    }
    pub(crate) fn bind_root(&self, root: Weak<crate::lifecycle::Fiber>) {
        *self.0.root.write().unwrap() = root;
    }
    /// Controller-local key, retained after removal as historical metadata.
    pub fn key(&self) -> &str {
        &self.0.key
    }
    /// Key prefixed by the owning entry when a controller is nested in a plugin.
    pub fn id(&self) -> &str {
        &self.0.id
    }
    pub fn metadata(&self) -> Option<&EntryMetadata> {
        self.0.metadata.as_deref()
    }
    fn access(&self) -> Option<Arc<Access>> {
        let shared = self.0.controller.upgrade()?;
        let access = shared
            .catalog
            .read()
            .unwrap()
            .entries
            .get(self.key())?
            .clone();
        (access.entry == *self).then_some(access)
    }
    /// Current controller snapshot; None until insert commits or after removal.
    pub fn snapshot(&self) -> Option<LiveEntrySnapshot> {
        Some(self.access()?.snapshot())
    }
    /// Current root, also visible during apply before the insert reply arrives.
    pub fn fiber(&self) -> Option<FiberHandle> {
        let fiber = FiberHandle::from_fiber(self.0.root.read().unwrap().upgrade()?);
        (fiber.state().state != FiberState::Disposed).then_some(fiber)
    }
    /// Upgrade only while this exact entry remains attached to an open controller.
    pub fn loader(&self) -> Option<LiveLoader> {
        self.access()?;
        let shared = self.0.controller.upgrade()?;
        if shared.closing.load(Ordering::Acquire) {
            return None;
        }
        let commands = shared.commands.upgrade()?;
        Some(LiveLoader {
            shared,
            commands,
            metadata: None,
        })
    }
}

impl FiberHandle {
    /// Configured loader entry, inherited by ordinary children. Requires loader.
    pub fn entry(&self) -> Option<LoaderEntry> {
        self.context()
            .extension::<EntryBinding>()
            .map(|binding| binding.0.clone())
    }
}

impl LiveLoader {
    /// Attach original configuration provenance to the next insertion.
    /// Direct typed updates retain prepared input separately via config::<P>.
    pub fn with_entry_metadata(&self, metadata: EntryMetadata) -> Self {
        Self {
            metadata: Some(Arc::new(metadata)),
            ..self.clone()
        }
    }
    pub fn entry(&self, key: &str) -> Option<LoaderEntry> {
        Some(
            self.shared
                .catalog
                .read()
                .unwrap()
                .entries
                .get(key)?
                .entry
                .clone(),
        )
    }
}
