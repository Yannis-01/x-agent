//! Lifetime of the Cordis observers and optional diagnostic receiver.
mod business;
mod events;
mod factory;
mod settings;
pub use factory::{Activation, Factory};

use crate::{
    Config, LOG_TARGET,
    diagnostics::Diagnostics,
    export, spool,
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
        events::subscribe(
            &ctx,
            tx.clone(),
            diagnostics.clone(),
            routes.traces.is_some(),
        )
        .map_err(std::io::Error::other)?;
        let subscription = (config.business_logs && routes.logs.is_some())
            .then(|| business::subscribe(tx, diagnostics.clone()));
        let (stop, shutdown) = oneshot::channel();
        // A Cordis task is cancelled on retirement, before it can flush. Instead, own the
        // task with a bounded deferred cleanup and abort even if cleanup itself is cancelled.
        let task = Worker(tokio::spawn(run(
            routes,
            config.storage_dir(),
            rx,
            shutdown,
            ReportOnDrop(diagnostics),
        )));
        ctx.defer("drain agent telemetry", move || async move {
            drop(subscription);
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
    directory: Option<std::path::PathBuf>,
    events: mpsc::Receiver<Event>,
    shutdown: oneshot::Receiver<()>,
    diagnostics: ReportOnDrop,
) {
    let (mut output, spans) = crate::queue::channels(crate::trace::MAX_RUNS, 2048);
    output.traces = routes.traces.is_some();
    let counts = diagnostics.0.clone();
    if let Some(dir) = directory
        && let Some(store) = spool::Store::open(dir, &routes, counts.clone()).await
    {
        drop(spans);
        output.checkpoint_starts = output.traces || routes.logs.is_some();
        output.journal = Some(Default::default());
        let (writer, wake) = store.writer();
        tokio::join!(
            project(events, shutdown, counts, output, Some(writer)),
            store.deliver(routes, wake)
        );
        store.close().await;
        return;
    }
    let (tx, rx) = mpsc::channel(512);
    output.signals = (routes.metrics.is_some() || routes.logs.is_some()).then_some(tx);
    let signals = crate::signals::run(routes.metrics, routes.logs, rx, &diagnostics.0);
    tokio::join!(
        project(events, shutdown, counts, output, None),
        async {
            if let Some(trace) = routes.traces {
                export::send(trace, spans, &diagnostics.0).await;
            }
        },
        signals
    );
}

async fn project(
    mut events: mpsc::Receiver<Event>,
    mut shutdown: oneshot::Receiver<()>,
    counts: Arc<Diagnostics>,
    mut output: crate::queue::Output,
    writer: Option<spool::Writer>,
) {
    let mut traces = Traces::new(counts.clone());
    let period = Duration::from_secs(60);
    let mut sweep = time::interval_at(time::Instant::now() + period, period);
    sweep.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut stopping = false;
    let timer = time::sleep(Duration::ZERO);
    tokio::pin!(timer);
    let mut armed = false;
    loop {
        let mut flush = false;
        tokio::select! {
            _ = &mut shutdown, if !stopping => {
                events.close();
                stopping = true;
            }
            _ = sweep.tick() => {
                let now = Instant::now();
                let at = std::time::SystemTime::now();
                loop {
                    traces.expire(now, at, &output);
                    if let (Some(writer),Some(batch)) = (&writer,&mut output.journal)
                        && batch.get_mut().full() {
                        writer.flush(batch.take()).await;
                        armed = false;
                    } else {
                        break;
                    }
                }
                if let Some(writer) = &writer {
                    writer.sweep().await;
                }
                counts.report();
            }
            _ = &mut timer, if armed => {
                flush = true;
            }
            next = events.recv() => match next {
                Some(event) => { traces.apply(event, &output); }
                None => break,
            }
        }
        if let (Some(writer), Some(batch)) = (&writer, &mut output.journal) {
            let batch = batch.get_mut();
            if flush || batch.full() {
                writer.flush(std::mem::take(batch)).await;
                armed = false;
            } else if !batch.empty() && !armed {
                timer
                    .as_mut()
                    .reset(time::Instant::now() + Duration::from_millis(200));
                armed = true;
            }
        }
    }
    let at = std::time::SystemTime::now();
    if let Some(writer) = writer {
        while traces.close_one(&output, at) {
            if let Some(batch) = &mut output.journal
                && batch.get_mut().full()
            {
                writer.flush(batch.take()).await;
            }
        }
        if let Some(batch) = output.journal {
            writer.flush(batch.into_inner()).await;
        }
    } else {
        traces.close(&output, at);
    }
}

#[cfg(test)]
#[path = "../tests/unit/plugin.rs"]
mod tests;
