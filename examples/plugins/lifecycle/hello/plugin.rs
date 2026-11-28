use crate::greeting::GreetingService;
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};

impl Service for GreetingService {
    const NAME: &'static str = "tutorial.greeting";
}

pub struct GreetingPlugin;

impl Plugin for GreetingPlugin {
    type Config = String;
    type Input = Arc<GreetingService>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        GreetingService::NAME
    }

    fn prepare(&self, prefix: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(GreetingService { prefix }))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(input.clone())?;
        Ok(())
    }
}
