//! Exact-publication mutation authority. Dropping control leaves scope ownership intact.
use super::{PluginRunContext, Resources};
use crate::{
    CleanupFailure, EffectHandle, GenerationClosed, Service, ServiceUpdateError,
    effect::Generation, runtime::RuntimeInner, service::Publication,
};
use std::{
    marker::PhantomData,
    sync::{Arc, Mutex, Weak},
};

/// Move-only control over the exact occurrence created by `PluginRunContext::provide`.
/// This is not reconstructed by name or recovered from a Context.
pub struct ServicePublication<S: Service> {
    context: crate::context::WeakContext,
    access: Option<Arc<super::RunAccess>>,
    runtime: Weak<RuntimeInner>,
    generation: Weak<Generation>,
    resources: Weak<Mutex<Resources>>,
    publication: Publication,
    cleanup: EffectHandle,
    service: PhantomData<fn() -> S>,
}
impl<S: Service> ServicePublication<S> {
    pub(super) fn new(
        scope: &PluginRunContext,
        publication: Publication,
        cleanup: EffectHandle,
    ) -> Self {
        Self {
            context: crate::context::WeakContext::new(&scope.context),
            access: scope.context.access.clone(),
            runtime: Arc::downgrade(&scope.context.inner),
            generation: Arc::downgrade(&scope.generation),
            resources: Arc::downgrade(&scope.resources),
            publication,
            cleanup,
            service: PhantomData,
        }
    }
    fn resources(&self) -> Result<Arc<Mutex<Resources>>, ServiceUpdateError> {
        let resources = self.resources.upgrade().ok_or(GenerationClosed)?;
        if !resources
            .lock()
            .expect("generation resources")
            .services
            .iter()
            .any(|entry| entry.occurrence == self.publication.occurrence)
        {
            return Err(ServiceUpdateError::NotProvided { name: S::NAME });
        }
        Ok(resources)
    }
    /// Replace the value of this occurrence. Existing value snapshots stay fixed;
    /// generation-bound reads see the new cell value. Refresh availability explicitly.
    /// Runs internal/set middleware; false means that the write was vetoed.
    pub fn set(&mut self, value: Option<Arc<S>>) -> Result<bool, ServiceUpdateError> {
        let context = self.context.upgrade().ok_or(GenerationClosed)?;
        let control = Self {
            context: self.context.clone(),
            access: self.access.clone(),
            runtime: self.runtime.clone(),
            generation: self.generation.clone(),
            resources: self.resources.clone(),
            publication: self.publication.clone(),
            cleanup: self.cleanup.clone(),
            service: PhantomData,
        };
        crate::service::control::set::<S>(&context, value, move |value| {
            control.set_uncontrolled(value)
        })
    }
    fn set_uncontrolled(&self, value: Option<Arc<S>>) -> Result<(), ServiceUpdateError> {
        let generation = self.generation.upgrade().ok_or(GenerationClosed)?;
        let (old, change) = generation.with_alive(|| {
            // Keep consumer-check evidence stable until a concurrent apply commits.
            let runtime = self.runtime.upgrade().ok_or(GenerationClosed)?;
            let _catalog = runtime.catalog();
            let resources = self.resources()?;
            let guard = resources.lock().expect("generation resources");
            if !guard
                .services
                .iter()
                .any(|entry| entry.occurrence == self.publication.occurrence)
            {
                return Err(ServiceUpdateError::NotProvided { name: S::NAME });
            }
            let old = self.publication.replace(value);
            let change = guard.published.then(|| self.publication.change(true));
            Ok::<_, ServiceUpdateError>((old, change))
        })??;
        drop(old);
        if let Some(change) = change {
            let runtime = self.runtime.upgrade().ok_or(GenerationClosed)?;
            crate::Context::from_runtime(runtime).notify_service(change);
        }
        Ok(())
    }
    /// Evaluate the owner's predicate outside all framework locks, then commit
    /// only if this exact occurrence and value revision are still current.
    pub fn refresh(&self) -> Result<(), ServiceUpdateError> {
        let generation = self.generation.upgrade().ok_or(GenerationClosed)?;
        self.resources()?;
        let evaluation = self.publication.evaluate();
        let (revision, available) = match &evaluation {
            Ok(value) => *value,
            Err(ServiceUpdateError::CheckPanicked) => self.publication.unavailable_snapshot(),
            Err(_) => unreachable!("evaluation only invokes a predicate"),
        };
        let notifications = generation.with_open(|| {
            let runtime = self.runtime.upgrade().ok_or(GenerationClosed)?;
            let mut catalog = runtime.catalog();
            let resources = self.resources()?;
            let resources = resources.lock().expect("generation resources");
            self.publication.commit_availability(revision, available)?;
            Ok::<_, ServiceUpdateError>(resources.published.then(|| {
                (
                    catalog.services.notifications([self.publication.key]),
                    self.publication.change(true),
                )
            }))
        })??;
        if let Some((notifications, change)) = notifications {
            notifications.notify();
            if let Some(runtime) = self.runtime.upgrade() {
                crate::Context::from_runtime(runtime).notify_service(change);
            }
        }
        evaluation.map(|_| ())
    }
    /// Withdraw and await reader drain. Once first polled, completion belongs to
    /// the framework even when the caller stops awaiting this future.
    pub async fn remove(self) -> Result<(), CleanupFailure> {
        self.cleanup.dispose().await
    }
}
