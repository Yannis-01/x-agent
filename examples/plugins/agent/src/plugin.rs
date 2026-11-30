use crate::{Agent, FileTools, Interaction, Model, SkillCatalog, Workspace};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, io, sync::Arc};

/// Adapter for an already constructed local capability.
pub struct Publish<T>(std::marker::PhantomData<fn() -> T>);
impl<T> Default for Publish<T> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<T: Service> Plugin for Publish<T> {
    type Config = T;
    type Input = Arc<T>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        T::NAME
    }
    fn prepare(&self, value: T) -> Result<Self::Input, Infallible> {
        Ok(Arc::new(value))
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, value: &Self::Input) -> Result<(), ResourceError> {
        ctx.provide(value.clone())?;
        Ok(())
    }
}

pub struct ToolsPlugin;
impl Plugin for ToolsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        FileTools::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<Workspace>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let workspace = ctx
            .service_snapshot::<Workspace>()
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(FileTools::new(workspace, ctx.cancellation())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

pub struct AgentPlugin;
impl Plugin for AgentPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        Agent::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
            .require::<FileTools>()
            .require::<SkillCatalog>()
            .require::<Model>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let agent = Agent {
            generation: ctx.cancellation(),
            tools: ctx.service_snapshot().map_err(io::Error::other)?,
            skills: ctx.service_snapshot().map_err(io::Error::other)?,
            model: ctx.service_snapshot().map_err(io::Error::other)?,
        };
        ctx.provide(Arc::new(agent)).map_err(io::Error::other)?;
        Ok(())
    }
}

/// Adds conversational sessions without changing the one-shot Agent API.
pub struct InteractionPlugin;
impl Plugin for InteractionPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        Interaction::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<Agent>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let interaction = Interaction {
            agent: ctx.service_snapshot().map_err(io::Error::other)?,
            generation: ctx.cancellation(),
        };
        ctx.provide(Arc::new(interaction))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
