//! Supported subset of @deepseek-ai/cordis 4.0.5 semantics for Rust plugins.
//! This adapter does not execute TypeScript or reproduce the JavaScript object model.
use super::BailValue;
use crate::sdk::FunctionPlugin;
use crate::{
    CallbackError, Context as NativeContext, DispatchError, Event, EventRouting, FiberHandle,
    InjectSpec, MountError, Plugin, PluginRunContext, PreparationError, PreparedPlugin,
};
use std::{error::Error, future::Future, sync::Arc};

#[derive(Debug, thiserror::Error)]
pub enum InjectError {
    #[error(transparent)]
    Preparation(#[from] PreparationError<CallbackError>),
    #[error(transparent)]
    Mount(#[from] MountError),
}

#[derive(Clone)]
pub struct Context {
    view: NativeContext,
    owner: Option<PluginRunContext>,
}
impl Context {
    /// Independent mounting, explicitly selected by the application.
    pub fn root(view: NativeContext) -> Self {
        Self { view, owner: None }
    }
    /// TS child ownership, explicitly granted by a native PluginRunContext.
    pub fn in_scope(scope: PluginRunContext) -> Self {
        Self {
            view: scope.context().clone(),
            owner: Some(scope),
        }
    }
    pub fn native(&self) -> &NativeContext {
        &self.view
    }
    pub async fn plugin<P: Plugin>(
        &self,
        prepared: PreparedPlugin<P>,
    ) -> Result<FiberHandle, MountError> {
        match &self.owner {
            Some(scope) => scope.mount(prepared).await,
            None => Ok(self.view.spawn(prepared).await?),
        }
    }
    pub async fn inject<F, Fut, E>(
        &self,
        name: impl Into<Arc<str>>,
        spec: InjectSpec,
        callback: F,
    ) -> Result<FiberHandle, InjectError>
    where
        F: Fn(PluginRunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Error + Send + Sync + 'static,
    {
        let plugin =
            FunctionPlugin::new(name, move |scope, _: Arc<()>| callback(scope)).inject(spec);
        Ok(self.plugin(PreparedPlugin::prepare(plugin, ())?).await?)
    }
    pub fn emit<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<(), DispatchError> {
        self.view.emit::<E>(routing, args)
    }
    pub async fn serial<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<Option<E::Output>, DispatchError>
    where
        E::Output: BailValue,
    {
        self.view.serial::<E>(routing, args).await
    }
    pub fn bail<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<crate::BailResult<E::Output>, DispatchError>
    where
        E::Output: BailValue,
    {
        self.view.bail::<E>(routing, args)
    }
}
