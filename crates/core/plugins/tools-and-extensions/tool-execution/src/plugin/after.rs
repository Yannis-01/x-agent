//! Whole-artifact governance with real SDK publication and effect ownership.
use crate::runtime::after::Assessment;
use cordis_plugin_sdk::*;
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{ScopeKey, ToolAfterHandler, ToolAfterRegistration, ToolPolicyId, ToolRuntimeError};
use tool_execution_contracts::{ToolAfterBinding, ToolAfterEvent, ToolAfterProducer, ToolRuntimeService};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone)]
pub struct ToolAfterPolicyConfig {
    pub id: ToolPolicyId,
    pub scope: ScopeKey,
    pub priority: i64,
    pub handler: ToolAfterHandler,
    /// Transport wrappers control continuation/acknowledgments. Materialization
    /// and effectful governance belong in the single typed handler.
    pub middleware: Vec<Listener<ToolAfterEvent>>,
}
pub struct ToolAfterPolicyPlugin;
impl Plugin for ToolAfterPolicyPlugin {
    type Config = ToolAfterPolicyConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "tool.execute.after.policy"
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
        install(context, config).await.map(|_| ())
    }
}
async fn install(
    context: PluginRunContext,
    config: &ToolAfterPolicyConfig,
) -> Result<ToolAfterRegistration, super::runtime::ToolRuntimeProviderError> {
    let runtime = context
        .service_snapshot::<ToolRuntimeService>()
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let outer_ns = context.context().new_event_namespace();
    let producer_ns = context.context().new_event_namespace();
    let outer = context
        .with_event_namespace(outer_ns)
        .map_err(ResourceError::from)?;
    let producer = context
        .with_event_namespace(producer_ns)
        .map_err(ResourceError::from)?;
    let receipt = Arc::new(OnceLock::<ToolAfterBinding>::new());
    for isolated in [&outer, &producer] {
        let receipt = receipt.clone();
        isolated.on_listen::<ToolAfterEvent, _>(
            ListenerOptions::global(),
            move |registration| {
                let (receipt, layer) = (receipt.clone(), Arc::new(()));
                Ok(registration.wrap_async(move |call| {
                    let (receipt, layer) = (receipt.clone(), layer.clone());
                    async move {
                        let binding = receipt
                            .get()
                            .ok_or_else(|| CallbackError::new("governance binding not installed"))?
                            .clone();
                        Assessment::intercept(binding, layer, call).await
                    }
                }))
            },
        )?;
    }
    for middleware in &config.middleware {
        outer.on(middleware.clone())?;
    }
    let (binding_receipt, handler) = (receipt.clone(), config.handler.clone());
    let resource = producer.on(Listener::<ToolAfterEvent>::around(move |_, request, _| {
        let (receipt, handler) = (binding_receipt.clone(), handler.clone());
        Box::pin(async move {
            let binding = receipt
                .get()
                .ok_or_else(|| CallbackError::new("governance binding not installed"))?
                .clone();
            Assessment::produce(binding, request, handler).await
        })
    }))?;
    let producer_owner = context
        .context()
        .fiber()
        .ok_or(ToolRuntimeError::Unavailable)?
        .id();
    let binding = ToolAfterBinding::new(
        config.id.clone(),
        config.scope.clone(),
        config.priority,
        outer_ns,
        EventRouting::TargetAndAncestors(outer.context().event_scope().clone()),
        context.cancellation(),
        ToolAfterProducer::new(
            producer_ns,
            producer.context().event_scope().clone(),
            resource,
            producer_owner,
        ),
    );
    receipt
        .set(binding.clone())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let owned = Arc::new(Mutex::new(None));
    let (retiring, service) = (owned.clone(), runtime.clone());
    context
        .defer("runtime-after-policy", move || async move {
            let registration = retiring
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?
                .take();
            match registration {
                Some(registration) => {
                    match service.unregister_after(&registration) {
                        Ok(_) | Err(ToolRuntimeError::Unavailable) => (),
                        Err(e) => return Err(e),
                    }
                    service.drain_after(&registration).await
                }
                None => Ok(()),
            }
        })
        .map_err(ResourceError::from)?;
    let mut ownership = owned.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
    let registration = runtime.register_after(binding)?;
    *ownership = Some(registration.clone());
    Ok(registration)
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/after.rs"]
mod tests;
