//! Explicit native setup and nested effect collection.
use super::PluginRunContext;
use crate::{
    CleanupFailure, EffectHandle, EffectMeta, GenerationCancellation, GenerationClosed,
    effect::{CleanupError, Generation},
};
use std::{
    error::Error,
    fmt,
    future::Future,
    sync::{Arc, Weak},
};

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
    initialization: Option<Initialization>,
}
pub(crate) type Initialization = futures_util::future::Shared<
    futures_util::future::BoxFuture<'static, Result<(), Arc<crate::CallbackError>>>,
>;
impl fmt::Debug for ResourceGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceGroup")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}
impl ResourceGroup {
    pub(crate) fn set_initialization(
        &mut self,
        setup: futures_util::future::Shared<
            futures_util::future::BoxFuture<'static, Result<(), Arc<crate::CallbackError>>>,
        >,
    ) {
        self.initialization = Some(setup);
    }
    /// Wait for the effect body to finish producing disposers. Does not dispose it.
    pub async fn ready(&self) -> Result<(), Arc<crate::CallbackError>> {
        match &self.initialization {
            Some(setup) => setup.clone().await,
            None => Ok(()),
        }
    }
    pub(crate) fn create(
        parent: &Arc<Generation>,
        label: impl Into<Arc<str>>,
    ) -> Result<Self, GenerationClosed> {
        let generation = parent.descendant();
        let child = generation.clone();
        let sponsor = generation.admission_parents[0].clone();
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
            initialization: None,
        })
    }
    pub fn new_child_group(&self, label: impl Into<Arc<str>>) -> Result<Self, GenerationClosed> {
        self.with_open(|| Self::create(&self.generation, label))
    }
    fn root(&self) -> &Weak<Generation> {
        &self.generation.admission_parents[0]
    }
    fn with_open<T>(
        &self,
        action: impl FnOnce() -> Result<T, GenerationClosed>,
    ) -> Result<T, GenerationClosed> {
        self.root()
            .upgrade()
            .ok_or(GenerationClosed)?
            .with_open(|| {
                if self.generation.admission_parents.iter().any(|generation| {
                    generation
                        .upgrade()
                        .is_none_or(|generation| generation.is_cancelled())
                }) {
                    return Err(GenerationClosed);
                }
                action()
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
        let owner = self.generation.owner.expect("resource group owner");
        self.with_open(|| {
            self.generation.register(label, move || {
                crate::lifecycle::in_fiber(owner, async { cleanup().await })
            })
        })
    }
    pub fn get_effects(&self) -> Vec<EffectMeta> {
        self.generation.effects()
    }
    pub fn cancellation(&self) -> GenerationCancellation {
        self.generation
            .admission_parents
            .iter()
            .filter_map(Weak::upgrade)
            .fold(self.generation.cancellation(), |signal, parent| {
                signal.with_parent(&parent.cancellation())
            })
    }
    pub fn request_close(&self) {
        if let Some(root) = self.root().upgrade() {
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

impl std::future::IntoFuture for ResourceGroup {
    type Output = Result<Self, Arc<crate::CallbackError>>;
    type IntoFuture = futures_util::future::BoxFuture<'static, Self::Output>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.ready().await?;
            Ok(self)
        })
    }
}

impl PluginRunContext {
    pub fn new_resource_group(
        &self,
        label: impl Into<Arc<str>>,
    ) -> Result<ResourceGroup, GenerationClosed> {
        ResourceGroup::create(&self.generation, label)
    }
}
