//! One trusted typed value producer, protected from transport wrapper returns.
use crate::runtime::rewrite::Assessment;
use cordis_plugin_sdk::*;
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{ScopeKey, ToolInputRewriteRegistration, ToolInputRewriter, ToolRuntimeError};
use tool_execution_contracts::{ToolInputRewriteBinding, ToolInputRewriteEvent, ToolRuntimeService};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct ToolInputRewriterConfig {
    pub scope: ScopeKey,
    pub priority: i64,
    pub rewriter: ToolInputRewriter,
}
pub struct ToolInputRewriterPlugin;
impl ToolInputRewriterPlugin {
    /// Install the same owned producer inside a business plugin's Cordis
    /// generation. The returned exact receipt can make its definition require
    /// this conversion; teardown withdraws the producer with that generation.
    pub async fn install_owned(
        context: PluginRunContext,
        config: &ToolInputRewriterConfig,
    ) -> Result<ToolInputRewriteRegistration, super::runtime::ToolRuntimeProviderError> {
        install(context, config)
            .await
            .map(|(registration, _)| registration)
    }
}

impl Plugin for ToolInputRewriterPlugin {
    type Config = ToolInputRewriterConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "tool.input.rewriter"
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
    config: &ToolInputRewriterConfig,
) -> Result<
    (ToolInputRewriteRegistration, ToolInputRewriteBinding),
    super::runtime::ToolRuntimeProviderError,
> {
    let runtime = context
        .service_snapshot::<ToolRuntimeService>()
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let namespace = context.context().new_event_namespace();
    let isolated = context
        .with_event_namespace(namespace)
        .map_err(ResourceError::from)?;
    let binding = ToolInputRewriteBinding::new(
        config.scope.clone(),
        config.priority,
        namespace,
        EventRouting::TargetAndAncestors(isolated.context().event_scope().clone()),
        context.cancellation(),
    );
    let intercept = binding.clone();
    isolated.on_listen::<ToolInputRewriteEvent, _>(
        ListenerOptions::global(),
        move |registration| {
            let (entry, layer) = (intercept.clone(), Arc::new(()));
            Ok(registration
                .wrap_async(move |call| Assessment::intercept(entry.clone(), layer.clone(), call)))
        },
    )?;
    let (entry, rewriter) = (binding.clone(), config.rewriter.clone());
    isolated.on(Listener::<ToolInputRewriteEvent>::around(
        move |_, request, _| {
            Box::pin(Assessment::produce(
                entry.clone(),
                request,
                rewriter.clone(),
            ))
        },
    ))?;
    let owned = Arc::new(Mutex::new(None));
    let retiring = owned.clone();
    let service = runtime.clone();
    context
        .defer("runtime-input-rewriter", move || async move {
            let registration = retiring
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?
                .take();
            match registration {
                Some(registration) => match service.unregister_rewrite(&registration) {
                    Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                    Err(error) => Err(error),
                },
                None => Ok(()),
            }
        })
        .map_err(ResourceError::from)?;
    let mut receipt = owned.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
    let registration = runtime.register_rewrite(binding.clone())?;
    *receipt = Some(registration.clone());
    Ok((registration, binding))
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/rewrite.rs"]
mod tests;
