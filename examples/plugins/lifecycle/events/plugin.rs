use cordis_rs::{
    Context, DispatchError, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    ResourceError, Service,
};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Tick;
impl Event for Tick {
    const NAME: &'static str = "tutorial.tick";
    type Args = usize;
    type Output = ();
}

pub struct TickSource;

impl Service for TickSource {
    const NAME: &'static str = "tutorial.tick-source";
}

impl TickSource {
    pub async fn emit(&self, context: &Context, value: usize) -> Result<(), DispatchError> {
        context
            .with_event_routing(cordis_rs::EventRouting::GlobalOnly)
            .parallel::<Tick>(value)
            .await
    }

    pub fn listen(
        &self,
        context: &PluginRunContext,
        listener: Listener<Tick>,
    ) -> Result<(), ResourceError> {
        context.on(listener.options(ListenerOptions::global()))?;
        Ok(())
    }
}

pub struct EventsPlugin;
impl Plugin for EventsPlugin {
    type Config = Arc<AtomicUsize>;
    type Input = Arc<AtomicUsize>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TickSource::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        counter: &Self::Input,
    ) -> Result<(), ResourceError> {
        let counter = counter.clone();
        let source = Arc::new(TickSource);
        source.listen(
            &ctx,
            Listener::<Tick>::observer(move |_, value| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(value, Ordering::SeqCst);
                    Ok(())
                }
            }),
        )?;
        ctx.provide(source)?;
        Ok(())
    }
}
