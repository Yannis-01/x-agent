//! Explicit native setup and nested effect collection.
use super::PluginRunContext;
use crate::{
    CleanupFailure, EffectHandle, EffectMeta, FiberId, GenerationCancellation, GenerationClosed,
    effect::{CleanupError, Generation},
};
use std::{
    error::Error,
    fmt,
    future::Future,
    sync::{Arc, Weak},
};
use tokio::runtime::Handle;

#[derive(Debug)]
pub struct EffectGroupFailure {
    pub failures: Arc<[CleanupFailure]>,
}
impl fmt::Display for EffectGroupFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} nested effect cleanups failed", self.failures.len())
    }
}
impl Error for EffectGroupFailure {}

#[derive(Clone)]
pub struct ResourceGroup {
    generation: Arc<Generation>,
    handle: EffectHandle,
    executor: Handle,
    owner: FiberId,
    root: Weak<Generation>,
    ancestors: Arc<[Weak<Generation>]>,
}
impl fmt::Debug for ResourceGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceGroup")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}
impl ResourceGroup {
    pub(crate) fn create(
        parent: &Arc<Generation>,
        root: Weak<Generation>,
        ancestors: Arc<[Weak<Generation>]>,
        executor: Handle,
        owner: FiberId,
        label: impl Into<Arc<str>>,
    ) -> Result<Self, GenerationClosed> {
        let generation = Generation::new_child(executor.clone(), Some(owner), ancestors.clone());
        let child = generation.clone();
        let sponsor = root.clone();
        let handle = parent
            .register(label, move || async move {
                if let Some(root) = sponsor.upgrade() {
                    let _ = root.with_alive(|| child.seal_gate());
                    child.signal_cancelled();
                }
                let failures = child.close().await;
                if failures.is_empty() {
                    Ok(())
                } else {
                    Err(EffectGroupFailure { failures })
                }
            })?
            .with_children(&generation);
        Ok(Self {
            generation,
            handle,
            executor,
            owner,
            root,
            ancestors,
        })
    }
    pub fn new_child_group(&self, label: impl Into<Arc<str>>) -> Result<Self, GenerationClosed> {
        self.root.upgrade().ok_or(GenerationClosed)?.with_open(|| {
            if self.ancestors.iter().any(|generation| {
                generation
                    .upgrade()
                    .is_none_or(|generation| generation.is_cancelled())
            }) {
                return Err(GenerationClosed);
            }
            let mut ancestors = self.ancestors.to_vec();
            ancestors.push(Arc::downgrade(&self.generation));
            Self::create(
                &self.generation,
                self.root.clone(),
                ancestors.into(),
                self.executor.clone(),
                self.owner,
                label,
            )
        })?
    }
    pub fn defer<F, Fut, E>(
        &self,
        label: impl Into<Arc<str>>,
        cleanup: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        let owner = self.owner;
        self.root.upgrade().ok_or(GenerationClosed)?.with_open(|| {
            if self.ancestors.iter().any(|generation| {
                generation
                    .upgrade()
                    .is_none_or(|generation| generation.is_cancelled())
            }) {
                return Err(GenerationClosed);
            }
            self.generation.register(label, move || {
                crate::lifecycle::in_fiber(owner, async { cleanup().await })
            })
        })?
    }
    pub fn get_effects(&self) -> Vec<EffectMeta> {
        self.generation.effects()
    }
    pub fn cancellation(&self) -> GenerationCancellation {
        self.ancestors
            .iter()
            .filter_map(Weak::upgrade)
            .fold(self.generation.cancellation(), |signal, parent| {
                signal.with_parent(&parent.cancellation())
            })
    }
    pub fn request_close(&self) {
        if let Some(root) = self.root.upgrade() {
            let _ = root.with_alive(|| self.generation.seal_gate());
        } else {
            self.generation.seal_gate();
        }
        self.generation.signal_cancelled();
        self.handle.request_dispose();
    }
    pub async fn close(&self) -> Result<(), CleanupFailure> {
        self.request_close();
        self.handle.dispose().await
    }
}

impl PluginRunContext {
    pub fn new_resource_group(
        &self,
        label: impl Into<Arc<str>>,
    ) -> Result<ResourceGroup, GenerationClosed> {
        ResourceGroup::create(
            &self.generation,
            Arc::downgrade(&self.generation),
            Arc::from([Arc::downgrade(&self.generation)]),
            self.context.inner.executor.clone(),
            self.id,
            label,
        )
    }
}
