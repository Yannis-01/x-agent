//! Optional typed Ask handler; interaction and persistence stay in its callback.
use crate::runtime::ask::Assessment;
use cordis_plugin_sdk::*;
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{ScopeKey, ToolAskHandler, ToolRuntimeError};
use tool_execution_contracts::{ToolAskBinding, ToolAskEvent, ToolRuntimeService};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct ToolAskHandlerConfig {
    pub scope: ScopeKey,
    pub priority: i64,
    pub handler: ToolAskHandler,
    /// Trusted wrappers may restrict a resolution, never manufacture a claim.
    pub middleware: Vec<Listener<ToolAskEvent>>,
}
pub struct ToolAskHandlerPlugin;
impl Plugin for ToolAskHandlerPlugin {
    type Config = ToolAskHandlerConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "tool.execute.ask.handler"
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
        let service = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let namespace = context.context().new_event_namespace();
        let isolated = context
            .with_event_namespace(namespace)
            .map_err(ResourceError::from)?;
        let binding = ToolAskBinding::new(
            config.scope.clone(),
            config.priority,
            namespace,
            EventRouting::TargetAndAncestors(isolated.context().event_scope().clone()),
            context.cancellation(),
        );
        let intercept = binding.clone();
        isolated.on_listen::<ToolAskEvent, _>(ListenerOptions::global(), move |registration| {
            let kind = registration.kind();
            let binding = intercept.clone();
            let layer = Arc::new(());
            Ok(registration.wrap_async(move |call| {
                crate::runtime::ask::intercept_layer(binding.clone(), layer.clone(), kind, call)
            }))
        })?;
        for middleware in &config.middleware {
            isolated.on(middleware.clone())?;
        }
        let (owned_binding, handler) = (binding.clone(), config.handler.clone());
        isolated.on(Listener::<ToolAskEvent>::around(move |_, request, next| {
            let (binding, handler) = (owned_binding.clone(), handler.clone());
            Box::pin(async move {
                let assessment = request
                    .binding::<Arc<Assessment>>()
                    .ok_or_else(|| CallbackError::new("missing Ask assessment"))?;
                match assessment.handle(&binding, &request, &handler).await? {
                    Some(result) => Ok(result),
                    None => next.run(request).await,
                }
            })
        }))?;
        let owned = Arc::new(Mutex::new(None));
        let retiring = owned.clone();
        let runtime = service.clone();
        context
            .defer("runtime-ask-handler", move || async move {
                let registration = retiring
                    .lock()
                    .map_err(|_| ToolRuntimeError::Unavailable)?
                    .take();
                match registration {
                    Some(registration) => match runtime.unregister_ask(&registration) {
                        Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                        Err(error) => Err(error),
                    },
                    None => Ok(()),
                }
            })
            .map_err(ResourceError::from)?;
        let mut owner = owned.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
        *owner = Some(service.register_ask(binding)?);
        Ok(())
    }
}
