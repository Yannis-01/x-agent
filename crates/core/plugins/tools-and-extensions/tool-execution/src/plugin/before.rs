//! Real Cordis before producer, registered on the existing Runtime service.
use crate::runtime::before::Assessment;
use cordis_plugin_sdk::*;
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{ScopeKey, ToolBeforeEvaluator, ToolBeforeRegistration, ToolPolicyId, ToolRuntimeError};
use tool_execution_contracts::{ToolBeforeBinding, ToolBeforeEvent, ToolRuntimeService};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct ToolBeforePolicyConfig {
    pub id: ToolPolicyId,
    pub scope: ScopeKey,
    pub priority: i64,
    pub evaluator: ToolBeforeEvaluator,
    /// Trusted Cordis wrappers around this one producer. They can restrict its
    /// verdict; skipping or replacing the bound producer never grants access.
    pub middleware: Vec<Listener<ToolBeforeEvent>>,
}
pub struct ToolBeforePolicyPlugin;
impl ToolBeforePolicyPlugin {
    /// Install the same required policy inside its business plugin generation.
    pub async fn install_owned(
        context: PluginRunContext,
        config: &ToolBeforePolicyConfig,
    ) -> Result<ToolBeforeRegistration, super::runtime::ToolRuntimeProviderError> {
        install(context, config).await
    }
}
impl Plugin for ToolBeforePolicyPlugin {
    type Config = ToolBeforePolicyConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "tool.execute.before.policy"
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
    config: &ToolBeforePolicyConfig,
) -> Result<ToolBeforeRegistration, super::runtime::ToolRuntimeProviderError> {
    let service = context
        .service_snapshot::<ToolRuntimeService>()
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let namespace = context.context().new_event_namespace();
    let isolated = context
        .with_event_namespace(namespace)
        .map_err(ResourceError::from)?;
    let policy_id = config.id.clone();
    isolated.on_listen::<ToolBeforeEvent, _>(ListenerOptions::global(), move |registration| {
        let kind = registration.kind();
        let id = policy_id.clone();
        Ok(registration.wrap_async(move |call| {
            crate::runtime::before::intercept_layer(id.clone(), kind, call)
        }))
    })?;
    for middleware in &config.middleware {
        isolated.on(middleware.clone())?;
    }
    let (id, evaluator, owner) = (
        config.id.clone(),
        config.evaluator.clone(),
        context.cancellation(),
    );
    isolated.on(Listener::<ToolBeforeEvent>::around(
        move |_, request, _next| {
            let (id, evaluator, owner) = (id.clone(), evaluator.clone(), owner.clone());
            Box::pin(async move {
                let assessment = request
                    .binding::<Arc<Assessment>>()
                    .ok_or_else(|| CallbackError::new("missing invocation assessment"))?;
                assessment.evaluate(&id, &request, &evaluator, &owner).await
            })
        },
    ))?;
    let owned = Arc::new(Mutex::new(None));
    let retiring = owned.clone();
    let runtime = service.clone();
    context
        .defer("runtime-before-policy", move || async move {
            let registration = retiring
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?
                .take();
            match registration {
                Some(registration) => match runtime.unregister_before(&registration) {
                    Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                    Err(error) => Err(error),
                },
                None => Ok(()),
            }
        })
        .map_err(ResourceError::from)?;
    // Serialize the publication receipt with cleanup claiming it. No user
    // callback runs during registration, and cleanup never misses a receipt.
    let mut owner = owned.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
    let registration = service.register_before(ToolBeforeBinding::new(
        config.id.clone(),
        config.scope.clone(),
        config.priority,
        namespace,
        EventRouting::TargetAndAncestors(isolated.context().event_scope().clone()),
        context.cancellation(),
    ))?;
    *owner = Some(registration.clone());
    Ok(registration)
}
