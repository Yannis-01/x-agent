//! Whole-artifact governance with real SDK publication and effect ownership.
use crate::runtime::after::Assessment;
use cordis_plugin_sdk::*;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tool_execution_contracts::{
    ScopeKey, ToolAfterHandler, ToolAfterRegistration, ToolPolicyId, ToolRuntimeError,
};
use tool_execution_contracts::{
    ToolAfterBinding, ToolAfterEvent, ToolAfterProducer, ToolRuntimeService,
};

#[derive(Clone)]
pub struct ToolAfterPolicyConfig {
    pub id: ToolPolicyId,
    pub scope: ScopeKey,
    pub priority: i64,
    pub handler: ToolAfterHandler,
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
    let handler = config.handler.clone();
    let policy_id = config.id.clone();
    let resource = context.on(Listener::<ToolAfterEvent>::around(
        move |_, request, next| {
            let handler = handler.clone();
            let policy_id = policy_id.clone();
            Box::pin(async move {
                let downstream = next.run(request.clone()).await?;
                Assessment::produce(
                    request,
                    policy_id,
                    handler,
                    Arc::new(downstream.value().clone()),
                )
                .await
            })
        },
    ))?;
    let producer_owner = context
        .context()
        .fiber()
        .ok_or(ToolRuntimeError::Unavailable)?
        .id();
    let binding = ToolAfterBinding::new(
        config.id.clone(),
        config.scope.clone(),
        config.priority,
        context.context().new_event_namespace(),
        EventRouting::TargetAndAncestors(context.context().event_scope().clone()),
        context.cancellation(),
        ToolAfterProducer::new(
            context.context().new_event_namespace(),
            context.context().event_scope().clone(),
            resource,
            producer_owner,
        ),
    );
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
