//! Trusted typed extension producers on the existing Runtime service.
use crate::runtime::engine::execution::{Session, Stage};
use cordis_plugin_sdk::*;
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{ScopeKey, ToolAroundHandler, ToolDelegateHandler, ToolRuntimeError};
use tool_execution_contracts::{ToolDelegateEvent, ToolDelegation, ToolExecuteEvent, ToolExecutionBinding, ToolRuntimeService};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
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
        let namespace = context.context().new_event_namespace();
        let isolated = context
            .with_event_namespace(namespace)
            .map_err(ResourceError::from)?;
        let binding = ToolExecutionBinding::new(
            config.scope.clone(),
            config.priority,
            namespace,
            EventRouting::TargetAndAncestors(isolated.context().event_scope().clone()),
            context.cancellation(),
            config.around.is_some(),
            config.delegate.is_some(),
        );
        if let Some(handler) = &config.around {
            let intercept = binding.clone();
            isolated.on_listen::<ToolExecuteEvent, _>(
                ListenerOptions::global(),
                move |registration| {
                    let entry = intercept.clone();
                    let layer = Arc::new(());
                    Ok(registration.wrap_async(move |call| {
                        Session::intercept(entry.clone(), Stage::Around, layer.clone(), call)
                    }))
                },
            )?;
            let (entry, handler) = (binding.clone(), handler.clone());
            isolated.on(Listener::<ToolExecuteEvent>::around(
                move |_, request, next| {
                    Box::pin(Session::around(
                        entry.clone(),
                        request,
                        handler.clone(),
                        next,
                    ))
                },
            ))?;
        }
        if let Some(handler) = &config.delegate {
            let intercept = binding.clone();
            isolated.on_listen::<ToolDelegateEvent, _>(
                ListenerOptions::global(),
                move |registration| {
                    let entry = intercept.clone();
                    let layer = Arc::new(());
                    Ok(registration.wrap_async(move |call| {
                        Session::intercept(entry.clone(), Stage::Delegate, layer.clone(), call)
                    }))
                },
            )?;
            let (entry, handler) = (binding.clone(), handler.clone());
            isolated.on(Listener::<ToolDelegateEvent>::around(
                move |_, request, next| {
                    let (entry, handler) = (entry.clone(), handler.clone());
                    Box::pin(async move {
                        match Session::delegate(entry, request.clone(), handler).await? {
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
