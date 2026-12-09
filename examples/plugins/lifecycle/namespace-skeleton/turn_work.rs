use crate::{business::CancelRequested, scopes::ObservationPoint};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service, TaskError, TaskHandle,
};
use std::{convert::Infallible, io, sync::Arc};
use tokio::sync::watch;

pub struct TurnWorker {
    task: TaskHandle<bool>,
}

impl Service for TurnWorker {
    const NAME: &'static str = "tutorial.namespace.turn-worker";
}

impl TurnWorker {
    pub async fn wait(&self) -> Result<bool, TaskError> {
        self.task.join().await.map(|stopped| *stopped)
    }
}

pub struct TurnWorkerPlugin;
impl Plugin for TurnWorkerPlugin {
    type Config = ObservationPoint;
    type Input = ObservationPoint;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        TurnWorker::NAME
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
        point: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let view = match point.namespace {
            Some(namespace) => owner
                .with_event_namespace(namespace)
                .map_err(io::Error::other)?,
            None => owner.clone(),
        }
        .with_event_scope(point.scope.clone())
        .map_err(io::Error::other)?;
        let (cancel, mut cancelled) = watch::channel(false);
        view.on(Listener::<CancelRequested>::observer_sync(move |_, _| {
            cancel.send_replace(true);
            Ok(())
        })
        .options(ListenerOptions::scoped()))
            .map_err(io::Error::other)?;
        let task = view
            .spawn_task(async move { cancelled.wait_for(|value| *value).await.is_ok() })
            .map_err(io::Error::other)?;
        owner
            .provide(Arc::new(TurnWorker { task }))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
