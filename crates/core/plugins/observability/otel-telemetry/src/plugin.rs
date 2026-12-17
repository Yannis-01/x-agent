//! Cordis lifetime and notification-only registration.
mod events;
mod factory;
mod settings;
pub use factory::{Activation, Factory};

use crate::{
    Config, LOG_TARGET,
    diagnostics::Diagnostics,
    export,
    trace::{Event, Traces},
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use std::{
    convert::Infallible,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time,
};

/// Only activation reads configuration. Runtime telemetry observes notifications.
pub struct OtelTelemetryPlugin;

impl Plugin for OtelTelemetryPlugin {
    type Config = Config;
    type Input = Config;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: Config) -> Result<Config, Infallible> {
        Ok(config)
    }

    fn inject(&self, config: &Config) -> InjectSpec {
        settings::inject(config)
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Config) -> Result<(), Self::ApplyError> {
        let targets = settings::load(&ctx, config)
            .await
            .map_err(std::io::Error::other)?;
        if targets.is_empty() {
            return Ok(());
        }
        let routes = export::Routes::build(targets);
        if routes.is_empty() {
            return Err(std::io::Error::other("OTel HTTP clients unavailable"));
        }
        let (tx, rx) = mpsc::channel(4096);
        let diagnostics = Arc::new(Diagnostics::default());
        events::subscribe(&ctx, tx, diagnostics.clone(), routes.traces.is_some())
            .map_err(std::io::Error::other)?;
        let (stop, shutdown) = oneshot::channel();
        // A Cordis task is cancelled on retirement, before it can flush. Instead, own the
        // task with a bounded deferred cleanup and abort even if cleanup itself is cancelled.
        let task = Worker(tokio::spawn(run(
            routes,
            rx,
            shutdown,
            ReportOnDrop(diagnostics),
        )));
        ctx.defer("drain agent telemetry", move || async move {
            let _ = stop.send(());
            task.drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

struct Worker(JoinHandle<()>);

// Keep the final counter snapshot even when a stalled upload outlives the drain
// budget. The guard belongs to the task so it runs after both futures stop.
struct ReportOnDrop(Arc<Diagnostics>);

impl Drop for ReportOnDrop {
    fn drop(&mut self) {
        self.0.report();
    }
}

impl Worker {
    async fn drain(mut self) {
        if !matches!(
            time::timeout(Duration::from_secs(3), &mut self.0).await,
            Ok(Ok(()))
        ) {
            tracing::warn!(target: LOG_TARGET, "OTel telemetry drain incomplete");
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run(
    routes: export::Routes,
    mut events: mpsc::Receiver<Event>,
    mut shutdown: oneshot::Receiver<()>,
    diagnostics: ReportOnDrop,
) {
    let (mut output, spans) = crate::queue::channels(crate::trace::MAX_RUNS, 2048);
    let (tx, rx) = mpsc::channel(512);
    output.traces = routes.traces.is_some();
    output.signals = (routes.metrics.is_some() || routes.logs.is_some()).then_some(tx);
    let signals = crate::signals::run(routes.metrics, routes.logs, rx, &diagnostics.0);
    let counts = diagnostics.0.clone();
    let project = async move {
        let mut traces = Traces::new(counts.clone());
        let period = Duration::from_secs(60);
        let mut sweep = time::interval_at(time::Instant::now() + period, period);
        sweep.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut stopping = false;
        loop {
            tokio::select! {
                _ = &mut shutdown, if !stopping => {
                    events.close();
                    stopping = true;
                }
                _ = sweep.tick() => {
                    traces.expire(Instant::now(), std::time::SystemTime::now(), &output);
                    counts.report();
                }
                next = events.recv() => match next {
                    Some(event) => { traces.apply(event, &output); }
                    None => break,
                }
            }
        }
        traces.close(&output, std::time::SystemTime::now());
    };
    tokio::join!(
        project,
        async {
            if let Some(trace) = routes.traces {
                export::send(trace, spans, &diagnostics.0).await;
            }
        },
        signals
    );
}

#[cfg(test)]
#[path = "../tests/unit/plugin.rs"]
mod tests;
