use crate::{
    business::{CancelRequested, DemoOrigin, ToolFinished},
    scopes::ObservationPoint,
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext};
use std::{convert::Infallible, io, sync::Arc, sync::Mutex};

#[derive(Default)]
pub struct Receipts {
    pub finished: Mutex<Vec<(&'static str, DemoOrigin)>>,
    pub cancelled: Mutex<Vec<&'static str>>,
}

pub struct ObserverConfig {
    pub points: Vec<ObservationPoint>,
    pub receipts: Arc<Receipts>,
}

pub struct ObserverPlugin;
impl Plugin for ObserverPlugin {
    type Config = ObserverConfig;
    type Input = ObserverConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "tutorial.namespace.observer"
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
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        for point in &config.points {
            let view = match point.namespace {
                Some(namespace) => owner
                    .with_event_namespace(namespace)
                    .map_err(io::Error::other)?,
                None => owner.clone(),
            }
            .with_event_scope(point.scope.clone())
            .map_err(io::Error::other)?;
            let label = point.label;
            let receipts = config.receipts.clone();
            view.on(Listener::<ToolFinished>::observer_sync(move |_, origin| {
                receipts.finished.lock().unwrap().push((label, origin));
                Ok(())
            })
            .options(ListenerOptions::scoped()))
                .map_err(io::Error::other)?;
            let receipts = config.receipts.clone();
            view.on(Listener::<CancelRequested>::observer_sync(move |_, _| {
                receipts.cancelled.lock().unwrap().push(label);
                Ok(())
            })
            .options(ListenerOptions::scoped()))
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
}
