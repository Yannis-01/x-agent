//! Optional typed Ask handler; interaction and persistence stay in its callback.
use crate::runtime::ask::Assessment;
use cordis_plugin_sdk::*;
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::*;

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
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let layer = Arc::new(());
        context.on_listen::<ToolAskEvent, _>(ListenerOptions::global(), move |registration| {
            let kind = registration.kind();
            let layer = layer.clone();
            Ok(registration.wrap_async(move |call| {
                crate::runtime::ask::intercept_layer(layer.clone(), kind, call)
            }))
        })?;
        for middleware in &config.middleware {
            context.on(middleware.clone())?;
        }
        let handler = config.handler.clone();
        context.on(Listener::<ToolAskEvent>::around(move |_, request, next| {
            let handler = handler.clone();
            Box::pin(async move {
                let assessment = request
                    .binding::<Arc<Assessment>>()
                    .ok_or_else(|| CallbackError::new("missing Ask assessment"))?;
                match assessment.handle(&request, &handler).await? {
                    Some(result) => Ok(result),
                    None => next.run(request).await,
                }
            })
        }))?;
        Ok(())
    }
}
