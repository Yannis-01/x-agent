//! Function authoring adapter over the native Plugin contract.
use crate::{InjectSpec, Plugin, PluginIdentity, PluginRunContext};
use futures_util::future::BoxFuture;
use std::{error::Error, future::Future, sync::Arc};

type FunctionApply<C> = dyn Fn(PluginRunContext, Arc<C>) -> BoxFuture<'static, Result<(), crate::CallbackError>>
    + Send
    + Sync;
type ConfigValidator<C> = dyn Fn(C) -> Result<C, crate::CallbackError> + Send + Sync;

/// Explicit Rust equivalent of a function/object plugin. Clones share the callback.
pub struct FunctionPlugin<C> {
    identity: PluginIdentity,
    name: Arc<str>,
    dependencies: InjectSpec,
    callback: Arc<FunctionApply<C>>,
    validate: Arc<ConfigValidator<C>>,
}

impl<C> Clone for FunctionPlugin<C> {
    fn clone(&self) -> Self {
        Self {
            identity: self.identity,
            name: self.name.clone(),
            dependencies: self.dependencies.clone(),
            callback: self.callback.clone(),
            validate: self.validate.clone(),
        }
    }
}

impl<C: Send + Sync + 'static> FunctionPlugin<C> {
    pub fn new<F, Fut, E>(name: impl Into<Arc<str>>, callback: F) -> Self
    where
        F: Fn(PluginRunContext, Arc<C>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Error + Send + Sync + 'static,
    {
        Self {
            identity: PluginIdentity::unique::<Self>(),
            name: name.into(),
            dependencies: InjectSpec::none(),
            callback: Arc::new(move |ctx, config| {
                let future = callback(ctx, config);
                Box::pin(async move { future.await.map_err(crate::CallbackError::with_source) })
            }),
            validate: Arc::new(Ok),
        }
    }

    pub fn inject(mut self, dependencies: InjectSpec) -> Self {
        self.dependencies = dependencies;
        self
    }

    pub fn validate<F, E>(mut self, validator: F) -> Self
    where
        F: Fn(C) -> Result<C, E> + Send + Sync + 'static,
        E: Error + Send + Sync + 'static,
    {
        self.validate =
            Arc::new(move |config| validator(config).map_err(crate::CallbackError::with_source));
        self
    }
}

impl<C: Send + Sync + 'static> Plugin for FunctionPlugin<C> {
    type Config = C;
    type Input = Arc<C>;
    type PrepareError = crate::CallbackError;
    type ApplyError = crate::CallbackError;
    fn name(&self) -> &str {
        &self.name
    }
    fn identity(&self) -> PluginIdentity {
        self.identity
    }
    fn prepare(&self, config: C) -> Result<Arc<C>, Self::PrepareError> {
        (self.validate)(config).map(Arc::new)
    }
    fn inject(&self, _: &Arc<C>) -> InjectSpec {
        self.dependencies.clone()
    }
    async fn apply(&self, ctx: PluginRunContext, input: &Arc<C>) -> Result<(), Self::ApplyError> {
        (self.callback)(ctx, input.clone()).await
    }
}
