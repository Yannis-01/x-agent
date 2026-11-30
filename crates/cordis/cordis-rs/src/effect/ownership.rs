//! Move cleanup responsibility without granting another plugin's resource authority.
use super::{
    Attachment, CleanupError, CleanupFailure, Effect, EffectHandle, Generation, GenerationClosed,
};
use crate::{ObservationHub, PluginRunContext, observation::LogLevel};
use std::{
    fmt,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum CleanupOwnershipError {
    #[error("cleanup owner has started closing")]
    Closing,
    #[error("cleanup has already started")]
    Disposing,
    #[error("cleanup belongs to a different Runtime")]
    WrongRuntime,
    #[error("cleanup is already attached")]
    AlreadyAttached,
    #[error("cleanup is not attached to a plugin")]
    NotAttached,
    #[error("plugin ownership would contain a cycle")]
    OwnershipCycle,
}

/// A move-only right to detach a custom cleanup created by owned_cleanup.
#[must_use]
pub struct OwnedCleanup {
    handle: EffectHandle,
    runtime_id: u64,
    observations: ObservationHub,
}
impl fmt::Debug for OwnedCleanup {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("OwnedCleanup")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

/// Drop requests asynchronous cleanup and reports a failure through the runtime.
/// Explicit dispose().await is required to observe completion before shutdown.
#[must_use]
pub struct DetachedCleanup {
    handle: Option<EffectHandle>,
    runtime_id: u64,
    observations: ObservationHub,
    observed: AtomicBool,
}
impl fmt::Debug for DetachedCleanup {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("DetachedCleanup")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not detach cleanup: {reason}")]
pub struct DetachCleanupError {
    pub reason: CleanupOwnershipError,
    pub cleanup: OwnedCleanup,
}
#[derive(Debug, thiserror::Error)]
#[error("could not adopt cleanup: {reason}")]
pub struct AdoptCleanupError {
    pub reason: CleanupOwnershipError,
    pub cleanup: DetachedCleanup,
}

impl OwnedCleanup {
    pub(crate) fn from_handle(scope: &PluginRunContext, handle: EffectHandle) -> Self {
        Self {
            handle,
            runtime_id: scope.context().inner.id,
            observations: scope.context().inner.observations.clone(),
        }
    }
    pub(crate) fn effect_handle(&self) -> EffectHandle {
        self.handle.clone()
    }
    pub fn is_disposed(&self) -> bool {
        self.handle.is_disposed()
    }
    pub async fn dispose(&self) -> Result<(), CleanupFailure> {
        self.handle.dispose().await
    }
    pub fn detach(self) -> Result<DetachedCleanup, DetachCleanupError> {
        self.detach_with(|| {})
    }
    pub(crate) fn detach_with(
        self,
        action: impl FnOnce(),
    ) -> Result<DetachedCleanup, DetachCleanupError> {
        let result = detach(&self.handle.effect, action);
        match result {
            Ok(()) => Ok(DetachedCleanup {
                handle: Some(self.handle),
                runtime_id: self.runtime_id,
                observations: self.observations,
                observed: AtomicBool::new(false),
            }),
            Err(reason) => Err(DetachCleanupError {
                reason,
                cleanup: self,
            }),
        }
    }
}

impl DetachedCleanup {
    pub fn is_disposed(&self) -> bool {
        self.handle.as_ref().is_none_or(EffectHandle::is_disposed)
    }
    pub async fn dispose(&self) -> Result<(), CleanupFailure> {
        let result = self
            .handle
            .as_ref()
            .expect("detached cleanup is owned")
            .dispose()
            .await;
        if self.is_disposed() {
            self.observed.store(true, Ordering::Release);
        }
        result
    }
}
impl Drop for DetachedCleanup {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take()
            && !self.observed.load(Ordering::Acquire)
        {
            let observations = self.observations.clone();
            let label = handle.effect.label.clone();
            let executor = handle.effect.executor.clone();
            handle.request_dispose();
            executor.spawn(async move {
                if let Err(error) = handle.dispose().await {
                    observations.log(
                        LogLevel::Warn,
                        "cordis.cleanup",
                        format!(
                            "detached cleanup {label} failed: {}",
                            error.kind().diagnostic_reason(),
                        ),
                    );
                }
            });
        }
    }
}

fn detach(effect: &Arc<Effect>, transfer: impl FnOnce()) -> Result<(), CleanupOwnershipError> {
    let previous = effect
        .location
        .lock()
        .expect("cleanup owner")
        .clone()
        .ok_or(CleanupOwnershipError::NotAttached)?;
    let owner = previous
        .owner
        .upgrade()
        .ok_or(CleanupOwnershipError::Closing)?;
    let mut gate = owner.gate.lock().expect("cleanup owner gate");
    if owner.is_cancelled() {
        return Err(CleanupOwnershipError::Closing);
    }
    let action = effect.cleanup.lock().expect("cleanup action");
    if action.is_none() {
        return Err(CleanupOwnershipError::Disposing);
    }
    let mut location = effect.location.lock().expect("cleanup owner");
    let matches = location
        .as_ref()
        .is_some_and(|current| current.id == previous.id && current.owner.ptr_eq(&previous.owner))
        && gate
            .entries
            .get(&previous.id)
            .is_some_and(|entry| Arc::ptr_eq(entry, effect));
    if !matches {
        return Err(CleanupOwnershipError::Closing);
    }
    transfer();
    let removed = gate.entries.remove(&previous.id);
    *location = None;
    drop(location);
    drop(action);
    drop(gate);
    drop(removed);
    Ok(())
}

fn attach(
    owner: &Arc<Generation>,
    effect: &Arc<Effect>,
    publish: impl FnOnce() -> Result<(), CleanupOwnershipError>,
) -> Result<(), CleanupOwnershipError> {
    let mut gate = owner.gate.lock().expect("cleanup owner gate");
    if owner.is_cancelled() {
        return Err(CleanupOwnershipError::Closing);
    }
    let action = effect.cleanup.lock().expect("cleanup action");
    if action.is_none() {
        return Err(CleanupOwnershipError::Disposing);
    }
    let mut location = effect.location.lock().expect("cleanup owner");
    if location.is_some() {
        return Err(CleanupOwnershipError::AlreadyAttached);
    }
    let id = gate.next_id;
    let next = id.checked_add(1).expect("cleanup identity exhausted");
    publish()?;
    gate.entries.insert(id, effect.clone());
    gate.next_id = next;
    *location = Some(Attachment {
        owner: Arc::downgrade(owner),
        id,
    });
    Ok(())
}

impl PluginRunContext {
    /// Custom cleanup only. Service/listener/task handles cannot be detached this way.
    pub fn owned_cleanup<F, Fut, E>(
        &self,
        label: impl Into<Arc<str>>,
        cleanup: F,
    ) -> Result<OwnedCleanup, GenerationClosed>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        Ok(OwnedCleanup {
            handle: self.defer(label, cleanup)?,
            runtime_id: self.context().inner.id,
            observations: self.context().inner.observations.clone(),
        })
    }

    pub fn adopt_cleanup(
        &self,
        cleanup: DetachedCleanup,
    ) -> Result<OwnedCleanup, AdoptCleanupError> {
        self.adopt_cleanup_with(cleanup, || Ok(()))
    }
    pub(crate) fn adopt_cleanup_with(
        &self,
        mut cleanup: DetachedCleanup,
        publish: impl FnOnce() -> Result<(), CleanupOwnershipError>,
    ) -> Result<OwnedCleanup, AdoptCleanupError> {
        if cleanup.runtime_id != self.context().inner.id {
            return Err(AdoptCleanupError {
                reason: CleanupOwnershipError::WrongRuntime,
                cleanup,
            });
        }
        let handle = cleanup.handle.as_ref().expect("detached cleanup is owned");
        if let Err(reason) = attach(&self.generation, &handle.effect, publish) {
            return Err(AdoptCleanupError { reason, cleanup });
        }
        Ok(OwnedCleanup {
            handle: cleanup.handle.take().expect("attached exactly once"),
            runtime_id: cleanup.runtime_id,
            observations: cleanup.observations.clone(),
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/effect/ownership.rs"]
mod tests;
