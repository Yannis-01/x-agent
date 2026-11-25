use crate::{events::TickSource, greeting::GreetingService};
use cordis_kernel::{ApplyContext, InjectSpec, Listener, Plugin};
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

pub struct AnnouncementPlugin;

impl Plugin for AnnouncementPlugin {
    type Config = Arc<Mutex<Vec<String>>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "tutorial.announcement"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<GreetingService>()
            .require::<TickSource>()
    }

    async fn apply(&self, ctx: ApplyContext, output: &Self::Input) -> Result<(), io::Error> {
        let greeting = ctx
            .try_service::<GreetingService>()
            .map_err(io::Error::other)?;
        let source = ctx.try_service::<TickSource>().map_err(io::Error::other)?;
        let output = output.clone();
        source
            .listen(
                &ctx,
                Listener::observer(move |_, value| {
                    let greeting = greeting.clone();
                    let output = output.clone();
                    async move {
                        output
                            .lock()
                            .unwrap()
                            .push(greeting.greet(&format!("tick {value}")));
                        Ok(())
                    }
                }),
            )
            .map_err(io::Error::other)
    }
}
