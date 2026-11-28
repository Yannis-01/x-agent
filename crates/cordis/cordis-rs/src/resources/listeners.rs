//! Listener registration and checks share the same resource owner.
use super::{
    ListenerRegistration, ListenerResource, PluginRunContext, ResourceError, remove_listener,
};
use crate::{
    CallbackError, EffectHandle, Listener, ListenerOptions,
    effect::Cleanup,
    event::{ListenerPolicy, ListenerRegistration as Registration, StagedListener},
    observation::ObservationKind,
};
use std::sync::{Arc, Mutex};

impl PluginRunContext {
    /// Register a listener owned by this plugin. Middleware uses the same on
    /// entry point with Listener::around, rather than a second registration API.
    pub fn on<E: crate::Event>(
        &self,
        options: ListenerOptions,
        listener: Listener<E>,
    ) -> Result<EffectHandle, ResourceError> {
        self.listen(options, listener)
    }

    pub fn once<E: crate::Event>(
        &self,
        options: ListenerOptions,
        listener: Listener<E>,
    ) -> Result<EffectHandle, ResourceError> {
        self.on(options.once(), listener)
    }
    /// Check ordinary listener registration across event types. Installing
    /// another check is a separate control operation and does not run this hook.
    pub fn on_any_listen<F>(
        &self,
        options: ListenerOptions,
        check: F,
    ) -> Result<EffectHandle, ResourceError>
    where
        F: Fn(
                crate::AnyListenerRegistration,
            ) -> Result<crate::AnyListenerRegistration, CallbackError>
            + Send
            + Sync
            + 'static,
    {
        if self.generation.is_cancelled() {
            return Err(crate::GenerationClosed.into());
        }
        let policy = crate::event::AnyListenerPolicy::new(check);
        let prepared = {
            let mut catalog = self.context.inner.catalog();
            catalog.events.prepare_any_listener_policy(
                self.context.event_namespace,
                &self.scope,
                self.id,
                self.cancellation(),
                options,
                &policy,
            )
        };
        self.register_listener::<crate::event::AnyListenerEvent>(prepared?, options)
    }
    /// Opt into observing/checking every event. Argument access is an explicit
    /// Any downcast; replacements must keep the original Rust argument type.
    /// A rejection is synchronous and precedes listener selection. Use
    /// Context::prepare_dispatch when application state must commit afterwards;
    /// this expresses the pre-dispatch guard purpose of TS internal/dispatch.
    pub fn on_any_dispatch<F>(
        &self,
        options: ListenerOptions,
        check: F,
    ) -> Result<EffectHandle, ResourceError>
    where
        F: Fn(crate::AnyDispatchRequest) -> Result<crate::AnyDispatchRequest, CallbackError>
            + Send
            + Sync
            + 'static,
    {
        if self.generation.is_cancelled() {
            return Err(crate::GenerationClosed.into());
        }
        let policy = crate::event::AnyDispatchPolicy::new(check);
        let prepared = {
            let mut catalog = self.context.inner.catalog();
            catalog.events.prepare_any_dispatch_policy(
                self.context.event_namespace,
                &self.scope,
                self.id,
                self.cancellation(),
                options,
                &policy,
            )
        };
        self.register_listener::<crate::event::AnyDispatchEvent>(prepared?, options)
    }
    /// Run a typed synchronous argument check before dispatch. It follows the
    /// same publication, routing, once and retirement rules as other listeners.
    pub fn on_dispatch<E, F>(
        &self,
        options: ListenerOptions,
        check: F,
    ) -> Result<EffectHandle, ResourceError>
    where
        E: crate::Event,
        F: Fn(crate::DispatchRequest<E>) -> Result<crate::DispatchRequest<E>, CallbackError>
            + Send
            + Sync
            + 'static,
    {
        if self.generation.is_cancelled() {
            return Err(crate::GenerationClosed.into());
        }
        let policy = crate::event::DispatchPolicy::new(check);
        let prepared = {
            let mut catalog = self.context.inner.catalog();
            catalog.events.prepare_dispatch_policy::<E>(
                self.context.event_namespace,
                &self.scope,
                self.id,
                self.cancellation(),
                options,
                &policy,
            )
        };
        self.register_listener::<E>(prepared?, options)
    }
    pub fn listen<E: crate::Event>(
        &self,
        options: ListenerOptions,
        listener: Listener<E>,
    ) -> Result<EffectHandle, ResourceError> {
        if self.generation.is_cancelled() {
            return Err(crate::GenerationClosed.into());
        }
        let local = self.context.staged_listeners();
        let policies = self.context.inner.catalog().events.policies::<E>(
            self.context.event_namespace,
            &self.scope,
            &local,
        )?;
        let mut registration = Registration::new(self.context.clone(), listener, options);
        for policy in policies {
            registration = policy.apply_policy(registration)?;
        }
        let (listener, options) = registration.into_parts();
        let staged = self
            .context
            .inner
            .catalog()
            .events
            .prepare(
                self.context.event_namespace,
                &self.scope,
                Some(self.id),
                Some(self.cancellation()),
                options,
                &listener,
            )?
            .with_context(&self.context);
        self.register_listener::<E>(staged, options)
    }

    pub fn on_listen<E, F>(
        &self,
        options: ListenerOptions,
        check: F,
    ) -> Result<EffectHandle, ResourceError>
    where
        E: crate::Event,
        F: Fn(Registration<E>) -> Result<Registration<E>, CallbackError> + Send + Sync + 'static,
    {
        if self.generation.is_cancelled() {
            return Err(crate::GenerationClosed.into());
        }
        let policy = ListenerPolicy::new(check);
        let prepared = {
            let mut catalog = self.context.inner.catalog();
            catalog.events.prepare_policy::<E>(
                self.context.event_namespace,
                &self.scope,
                self.id,
                self.cancellation(),
                options,
                &policy,
            )
        };
        let staged = prepared?;
        self.register_listener::<E>(staged, options)
    }

    fn register_listener<E: crate::Event>(
        &self,
        staged: StagedListener,
        options: ListenerOptions,
    ) -> Result<EffectHandle, ResourceError> {
        let inner = &self.context.inner;
        let registration = Arc::new(ListenerRegistration {
            name: E::NAME,
            occurrence: staged.occurrence(),
            retired: Mutex::new(None),
        });
        let runtime = Arc::downgrade(inner);
        let held = Arc::downgrade(&self.resources);
        let owned = registration.clone();
        let cleanup: Cleanup = Box::new(move || {
            Box::pin(async move {
                if let Some(inner) = runtime.upgrade() {
                    remove_listener(&inner, held.upgrade(), &owned).await;
                }
                Ok(())
            })
        });
        let (outcome, effect) = self.generation.register_with(E::NAME, cleanup, || {
            let mut catalog = inner.catalog();
            let mut resources = self.resources.lock().expect("generation resources");
            let outcome = if resources.published {
                catalog
                    .events
                    .preflight(&[&staged])
                    .map_err(ResourceError::from)?;
                Some(catalog.events.publish(vec![staged]))
            } else {
                staged.make_local();
                resources.listeners.push(ListenerResource {
                    staged: Some(staged),
                    registration: registration.clone(),
                });
                return Ok(None);
            };
            resources.listeners.push(ListenerResource {
                staged: None,
                registration: registration.clone(),
            });
            Ok::<_, ResourceError>(outcome)
        })?;
        registration.occurrence.bind_admission(effect.downgrade());
        if let Some(discarded) = outcome {
            drop(discarded);
            inner
                .observations
                .publish(ObservationKind::ListenerRegistration {
                    event: E::NAME.into(),
                    registered: true,
                });
        }
        if options.is_once() {
            registration
                .occurrence
                .release_once_with(effect.downgrade());
        }
        Ok(effect.reject_wait(move || registration.occurrence.is_invoking()))
    }
}
