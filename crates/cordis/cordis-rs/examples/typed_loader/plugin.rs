use super::services::{Greeting, Sequence};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use std::{convert::Infallible, sync::Arc};

pub struct GreetingPlugin;
impl Plugin for GreetingPlugin {
    type Config = String;
    type Input = String;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "example.greeting-plugin"
    }
    fn prepare(&self, config: String) -> Result<String, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &String) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, config: &String) -> Result<(), ResourceError> {
        scope.provide(Arc::new(Greeting::new(config.clone())))?;
        Ok(())
    }
}

pub struct SequencePlugin;
impl Plugin for SequencePlugin {
    type Config = u64;
    type Input = u64;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "example.sequence-plugin"
    }
    fn prepare(&self, config: u64) -> Result<u64, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &u64) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, config: &u64) -> Result<(), ResourceError> {
        scope.provide(Arc::new(Sequence::new(*config)))?;
        Ok(())
    }
}
