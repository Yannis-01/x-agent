use cordis_plugin_sdk::{
    Context, DispatchError, Event, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DemoOrigin {
    pub workspace: Option<&'static str>,
    pub session: Option<&'static str>,
    pub turn: Option<&'static str>,
    pub execution: Option<&'static str>,
    pub agent_run: Option<&'static str>,
    pub tool_call: Option<&'static str>,
    pub attempt: Option<u32>,
}

pub struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "tutorial.namespace.tool-finished";
    type Args = DemoOrigin;
    type Output = ();
}

pub struct CancelRequested;
impl Event for CancelRequested {
    const NAME: &'static str = "tutorial.namespace.cancel-requested";
    type Args = DemoOrigin;
    type Output = ();
}

#[derive(Clone)]
pub struct DemoFeedback {
    context: Context,
    origin: DemoOrigin,
}

impl DemoFeedback {
    pub(crate) fn bind(context: Context, origin: DemoOrigin) -> Self {
        Self { context, origin }
    }

    pub async fn finished(&self) -> Result<(), DispatchError> {
        self.context
            .parallel::<ToolFinished>(self.origin.clone())
            .await
    }
}

pub struct SharedTool;
impl Service for SharedTool {
    const NAME: &'static str = "tutorial.namespace.shared-tool";
}

impl SharedTool {
    pub async fn run(
        &self,
        input: String,
        feedback: DemoFeedback,
    ) -> Result<String, DispatchError> {
        let output = input.to_uppercase();
        tokio::task::yield_now().await;
        feedback.finished().await?;
        Ok(output)
    }
}

pub struct SharedToolPlugin;
impl Plugin for SharedToolPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SharedTool::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        owner: PluginRunContext,
        _: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        owner.provide(Arc::new(SharedTool))?;
        Ok(())
    }
}
