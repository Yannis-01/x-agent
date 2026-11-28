//! Common authoring names operate on the existing Context and Plugin types.
use super::{AcquireError, FunctionPlugin, ResourceGroupExt};
use crate::{
    Context, FiberHandle, GenerationClosed, InjectSpec, MountError, Plugin, PluginRunContext,
    PreparationError, PreparedPlugin, ResourceError, ResourceGroup, Service, ServicePublication,
    ServiceRef,
};
use std::{error::Error, future::Future, sync::Arc};

#[derive(Debug, thiserror::Error)]
pub enum PluginError<E: Error + Send + Sync + 'static> {
    #[error(transparent)]
    Preparation(#[from] PreparationError<E>),
    #[error(transparent)]
    Mount(#[from] MountError),
    #[error(transparent)]
    Lifecycle(#[from] crate::LifecycleError),
}

impl Context {
    /// Root/host installation. PluginRunContext::plugin instead owns a child.
    pub fn plugin<P: Plugin>(
        &self,
        plugin: P,
        config: P::Config,
    ) -> impl Future<Output = Result<FiberHandle, PluginError<P::PrepareError>>> + Send + 'static + use<P>
    {
        let prepared = PreparedPlugin::prepare(plugin, config);
        let ctx = self.clone();
        let executor = self.inner().microtasks.clone();
        let call = crate::execution::start(&executor, async move {
            let fiber = ctx.spawn(prepared?).await?;
            fiber.ready().await?;
            Ok(fiber)
        });
        async move {
            call.await
                .map_err(|_| crate::LifecycleError::DriverStopped)?
        }
    }

    pub fn get<S: Service>(&self) -> Result<ServiceRef<S>, crate::ServiceLookupError> {
        self.service_ref()
    }
    pub fn extend<T: Send + Sync + 'static>(&self, value: T) -> Self {
        self.with_extension(value)
    }
    pub fn isolate<S: Service>(&self) -> Self {
        self.with_realm::<S>(self.new_realm::<S>())
            .expect("new realm belongs to this context")
    }
    pub fn intercept<S: crate::InterceptedService>(&self, config: S::Intercept) -> Self {
        self.with_service_intercept::<S>(config)
    }
}

impl PluginRunContext {
    pub fn plugin<P: Plugin>(
        &self,
        plugin: P,
        config: P::Config,
    ) -> impl Future<Output = Result<FiberHandle, PluginError<P::PrepareError>>> + Send + 'static + use<P>
    {
        let prepared = PreparedPlugin::prepare(plugin, config);
        let ctx = self.clone();
        let executor = self.context().inner().microtasks.clone();
        let call = crate::execution::start(&executor, async move {
            let fiber = ctx.mount(prepared?).await?;
            fiber.ready().await?;
            Ok(fiber)
        });
        async move {
            call.await
                .map_err(|_| crate::LifecycleError::DriverStopped)?
        }
    }

    pub fn inject<F, Fut, E>(
        &self,
        name: impl Into<Arc<str>>,
        spec: InjectSpec,
        callback: F,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<FiberHandle, PluginError<crate::CallbackError>>,
    >
    where
        F: Fn(PluginRunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Error + Send + Sync + 'static,
    {
        let plugin = FunctionPlugin::new(name, move |ctx, _: Arc<()>| callback(ctx)).inject(spec);
        Box::pin(self.plugin(plugin, ()))
    }

    /// Service calls through this handle retain their provider automatically.
    pub fn get<S: Service>(&self) -> Result<ServiceRef<S>, crate::ServiceLookupError> {
        self.service_ref()
    }
    pub fn provide<S: Service>(
        &self,
        value: Arc<S>,
    ) -> Result<ServicePublication<S>, ResourceError> {
        self.publish(value)
    }
    pub fn extend<T: Send + Sync + 'static>(&self, value: T) -> Self {
        self.with_extension(value)
    }
    pub fn isolate<S: Service>(&self) -> Self {
        self.with_realm::<S>(self.new_realm::<S>())
            .expect("new realm belongs to this context")
    }
    pub fn intercept<S: crate::InterceptedService>(&self, config: S::Intercept) -> Self {
        self.with_service_intercept::<S>(config)
    }

    /// Execute setup immediately and register its returned cleanup. As in TS,
    /// other registrations inside setup remain independently Fiber-owned unless
    /// their disposers are explicitly returned/composed by the effect.
    pub fn effect<F, D, Fut, E, C>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> Result<ResourceGroup, AcquireError<E>>
    where
        F: FnOnce(PluginRunContext) -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<Box<dyn Error + Send + Sync>> + 'static,
    {
        let label = label.into();
        let group = self.effect_scope().new_resource_group(label)?;
        let ctx = self.clone();
        match group.acquire("setup", || setup(ctx)) {
            Ok(_) => Ok(group),
            Err(error) => {
                group.request_close();
                Err(error)
            }
        }
    }

    /// Start asynchronous setup immediately, returning a future for its result.
    /// Framework-owned setup survives cancellation of that wait; disposal waits
    /// for the returned cleanup, as TS effect's Promise/disposer barrier does.
    pub fn effect_async<F, Fut, D, CleanupFuture, E, C>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> futures_util::future::BoxFuture<'static, Result<ResourceGroup, AcquireError<E>>>
    where
        F: FnOnce(PluginRunContext) -> Fut + Send + 'static,
        Fut: Future<Output = Result<D, E>> + Send + 'static,
        D: FnOnce() -> CleanupFuture + Send + 'static,
        CleanupFuture: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<Box<dyn Error + Send + Sync>> + 'static,
    {
        let ctx = self.clone();
        let executor = self.context().inner().microtasks.clone();
        let prepared = self.effect_scope().new_resource_group(label);
        let initialized = prepared.and_then(|group| {
            let (send_cleanup, cleanup) = tokio::sync::oneshot::channel::<D>();
            group.defer("setup", move || async move {
                match cleanup.await {
                    Ok(cleanup) => cleanup().await.map_err(Into::into),
                    Err(_) => Ok(()),
                }
            })?;
            let (ready, result) = tokio::sync::oneshot::channel();
            use futures_util::FutureExt;
            let failed_group = group.clone();
            let initialize = Box::pin(async move {
                let result = std::panic::AssertUnwindSafe(async { setup(ctx).await })
                    .catch_unwind()
                    .await;
                let outcome = match result {
                    Ok(Ok(cleanup)) => {
                        if let Err(cleanup) = send_cleanup.send(cleanup) {
                            let _ = cleanup().await;
                        }
                        Ok(())
                    }
                    Ok(Err(error)) => Err(AcquireError::Setup(error)),
                    Err(payload) => {
                        crate::panic_boundary::discard(payload);
                        Err(AcquireError::Panicked)
                    }
                };
                if outcome.is_err() {
                    failed_group.request_close();
                }
                let _ = ready.send(outcome);
            });
            let _call = crate::execution::start(&executor, initialize);
            Ok((group, result))
        });
        Box::pin(async move {
            let (group, result) = initialized?;
            match result.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let _ = group.close().await;
                    return Err(error);
                }
                Err(_) => {
                    group.request_close();
                    return Err(AcquireError::Closed(GenerationClosed));
                }
            }
            Ok(group)
        })
    }
}
