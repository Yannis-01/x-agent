//! Custom effects owned by a stable Fiber, independent of run permissions.
use super::{Fiber, FiberHandle};
use crate::{
    EffectHandle, EffectMeta, GenerationClosed, PluginRunContext, ResourceGroup,
    effect::{CleanupError, Generation},
};
use std::{
    fmt,
    future::Future,
    sync::{Arc, Weak},
};

/// A stable Fiber's custom cleanup admission capability. Pending effects survive
/// dependency recovery; the next unload or final disposal closes them. This
/// never revives a retired PluginRunContext's service/task/publication rights.
#[derive(Clone)]
pub struct FiberEffectScope {
    fiber: Weak<Fiber>,
}
impl fmt::Debug for FiberEffectScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FiberEffectScope").finish_non_exhaustive()
    }
}
impl FiberEffectScope {
    pub(super) fn new(fiber: &Arc<Fiber>) -> Self {
        Self {
            fiber: Arc::downgrade(fiber),
        }
    }
    pub(crate) fn closed() -> Self {
        Self { fiber: Weak::new() }
    }
    /// Register a custom cleanup on the current Fiber effect epoch. Admission
    /// and owner stop are linearized; callbacks execute outside the owner gate.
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
        let label = label.into();
        let fiber = self.fiber.upgrade().ok_or(GenerationClosed)?;
        let generation = {
            let control = fiber.control.lock().unwrap();
            if control.terminal || fiber.snapshot().state == super::FiberState::Unloading {
                return Err(GenerationClosed);
            }
            control.fiber_effects.clone()
        };
        let id = fiber.id;
        generation.register(label, move || {
            crate::lifecycle::in_fiber(id, async move { cleanup().await })
        })
    }
    /// An explicit nested group belongs to the admission epoch, and remains
    /// closed after that epoch unloads even if the Fiber subsequently resumes.
    pub fn new_resource_group(
        &self,
        label: impl Into<Arc<str>>,
    ) -> Result<ResourceGroup, GenerationClosed> {
        let label = label.into();
        let fiber = self.fiber.upgrade().ok_or(GenerationClosed)?;
        let generation = {
            let control = fiber.control.lock().unwrap();
            if control.terminal || fiber.snapshot().state == super::FiberState::Unloading {
                return Err(GenerationClosed);
            }
            control.fiber_effects.clone()
        };
        ResourceGroup::create(
            &generation,
            Arc::downgrade(&generation),
            Arc::from([Arc::downgrade(&generation)]),
            fiber.context.inner().executor.clone(),
            fiber.id,
            label,
        )
    }
    /// Snapshot only this stable owner's effects, including nested metadata.
    pub fn get_effects(&self) -> Vec<EffectMeta> {
        self.fiber
            .upgrade()
            .map(|fiber| fiber.control.lock().unwrap().fiber_effects.effects())
            .unwrap_or_default()
    }
}
impl FiberHandle {
    /// Retain custom effect ownership across run generations without retaining
    /// admission after explicit Fiber termination.
    pub fn effect_scope(&self) -> FiberEffectScope {
        FiberEffectScope::new(&self.0)
    }
}
impl PluginRunContext {
    /// Get this caller Fiber's stable custom-effect scope. A saved run context
    /// may use it while Pending; all other run-context permissions stay closed.
    pub fn effect_scope(&self) -> FiberEffectScope {
        self.context()
            .fiber()
            .map(|fiber| fiber.effect_scope())
            .unwrap_or_else(FiberEffectScope::closed)
    }
}

impl Fiber {
    pub(super) fn fresh_effects(&self) -> Arc<Generation> {
        Generation::new(self.context.inner().executor.clone(), Some(self.id))
    }
}
