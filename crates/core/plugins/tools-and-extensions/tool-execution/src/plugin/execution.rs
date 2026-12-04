//! Trusted typed extension producers on the existing Runtime service.
use crate::runtime::engine::execution::{Session, Stage};
use cordis_plugin_sdk::*;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tool_execution_contracts::*;
use tool_execution_contracts::{
    ScopeKey, ToolAroundHandler, ToolDelegateHandler, ToolRuntimeError,
};
use tool_execution_contracts::{
    ToolDelegateEvent, ToolDelegation, ToolExecuteEvent, ToolExecutionBinding, ToolRuntimeService,
};

#[derive(Clone)]
pub struct ToolExecutionExtensionConfig {
    pub scope: ScopeKey,
    pub priority: i64,
    pub around: Option<ToolAroundHandler>,
    pub delegate: Option<ToolDelegateHandler>,
}
pub struct ToolExecutionExtensionPlugin;
impl Plugin for ToolExecutionExtensionPlugin {
    type Config = ToolExecutionExtensionConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "tool.execute.extension"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let binding = ToolExecutionBinding::new(
            config.scope.clone(),
            config.priority,
            context.context().new_event_namespace(),
            EventRouting::TargetAndAncestors(context.context().event_scope().clone()),
            context.cancellation(),
            config.around.is_some(),
            config.delegate.is_some(),
        );
        let layer = Arc::new(());
        if let Some(handler) = &config.around {
            let layer = layer.clone();
            context.on_listen::<ToolExecuteEvent, _>(
                ListenerOptions::global(),
                move |registration| {
                    let layer = layer.clone();
                    Ok(registration.wrap_async(move |call| {
                        Session::intercept(Stage::Around, layer.clone(), call)
                    }))
                },
            )?;
            let handler = handler.clone();
            context.on(Listener::<ToolExecuteEvent>::around(
                move |_, request, next| Box::pin(Session::around(request, handler.clone(), next)),
            ))?;
        }
        if let Some(handler) = &config.delegate {
            context.on_listen::<ToolDelegateEvent, _>(
                ListenerOptions::global(),
                move |registration| {
                    let layer = layer.clone();
                    Ok(registration.wrap_async(move |call| {
                        Session::intercept(Stage::Delegate, layer.clone(), call)
                    }))
                },
            )?;
            let handler = handler.clone();
            context.on(Listener::<ToolDelegateEvent>::around(
                move |_, request, next| {
                    let handler = handler.clone();
                    Box::pin(async move {
                        match Session::delegate(request.clone(), handler).await? {
                            Some(output) => Ok(ToolDelegation::Handled(output)),
                            None => next.run(request).await,
                        }
                    })
                },
            ))?;
        }
        let owned = Arc::new(Mutex::new(None));
        let retiring = owned.clone();
        let service = runtime.clone();
        context
            .defer("runtime-execution-extension", move || async move {
                let registration = retiring
                    .lock()
                    .map_err(|_| ToolRuntimeError::Unavailable)?
                    .take();
                match registration {
                    Some(registration) => {
                        match service.unregister_execution(&registration) {
                            Ok(_) | Err(ToolRuntimeError::Unavailable) => {}
                            Err(error) => return Err(error),
                        }
                        service.drain_execution(&registration).await
                    }
                    None => Ok(()),
                }
            })
            .map_err(ResourceError::from)?;
        let mut owner = owned.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
        *owner = Some(runtime.register_execution(binding)?);
        Ok(())
    }
}
