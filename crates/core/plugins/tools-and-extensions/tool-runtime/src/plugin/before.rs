//! Public before-policy listener registered in a business plugin generation.
use crate::runtime::before::Assessment;
use cordis_plugin_sdk::*;
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::ToolBeforeEvent;
use tool_execution_contracts::*;
use tool_execution_contracts::{ScopeKey, ToolBeforeEvaluator};

#[derive(Clone)]
pub struct ToolBeforePolicyConfig {
    pub id: ToolPolicyId,
    pub scope: ScopeKey,
    pub priority: i64,
    pub evaluator: ToolBeforeEvaluator,
    /// Trusted wrappers around this listener. They can restrict its verdict;
    /// skipping or replacing the bound producer never grants access.
    pub middleware: Vec<Listener<ToolBeforeEvent>>,
}
pub struct ToolBeforePolicyPlugin;
impl ToolBeforePolicyPlugin {
    /// Install the same policy inside its business plugin generation.
    pub async fn install_owned(
        context: PluginRunContext,
        config: &ToolBeforePolicyConfig,
    ) -> Result<(), super::runtime::ToolRuntimeProviderError> {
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
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        install(context, config).await
    }
}
async fn install(
    context: PluginRunContext,
    config: &ToolBeforePolicyConfig,
) -> Result<(), super::runtime::ToolRuntimeProviderError> {
    context.on_listen::<ToolBeforeEvent, _>(ListenerOptions::global(), move |registration| {
        let kind = registration.kind();
        Ok(
            registration
                .wrap_async(move |call| crate::runtime::before::intercept_layer(kind, call)),
        )
    })?;
    for middleware in &config.middleware {
        context.on(middleware.clone())?;
    }
    let (id, evaluator, owner) = (
        config.id.clone(),
        config.evaluator.clone(),
        context.cancellation(),
    );
    context.on(Listener::<ToolBeforeEvent>::around(
        move |_, request, next| {
            let (id, evaluator, owner) = (id.clone(), evaluator.clone(), owner.clone());
            Box::pin(async move {
                let assessment = request
                    .binding::<Arc<Assessment>>()
                    .ok_or_else(|| CallbackError::new("missing invocation assessment"))?;
                let own = assessment
                    .evaluate(&request, &id, &evaluator, &owner)
                    .await?;
                let downstream = next.run(request).await?;
                Ok(crate::runtime::before::restrict(own, downstream))
            })
        },
    ))?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/before.rs"]
mod tests;
