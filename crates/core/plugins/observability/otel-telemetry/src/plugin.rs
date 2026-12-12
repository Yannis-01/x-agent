//! Cordis lifetime and notification-only registration.
mod events;
mod factory;
pub use factory::{Activation, Factory};

use crate::{
    Config, LOG_TARGET, export,
    trace::{Event, Traces},
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time,
};

/// Observes notifications, with no service dependencies or decision callbacks.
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

    fn inject(&self, _: &Config) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Config) -> Result<(), Self::ApplyError> {
        let client = export::client(config)
            .map_err(|_| std::io::Error::other("OTel HTTP client unavailable"))?;
        let (tx, rx) = mpsc::channel(4096);
        let dropped = Arc::new(AtomicUsize::new(0));
        events::subscribe(&ctx, tx, dropped.clone()).map_err(std::io::Error::other)?;
        let (stop, shutdown) = oneshot::channel();
        // A Cordis task is cancelled on retirement, before it can flush. Instead, own the
        // task with a bounded deferred cleanup and abort even if cleanup itself is cancelled.
        let task = Worker(tokio::spawn(run(
            client,
            config.clone(),
            rx,
            shutdown,
            dropped,
        )));
        ctx.defer("drain agent traces", move || async move {
            let _ = stop.send(());
            task.drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

struct Worker(JoinHandle<()>);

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
    client: reqwest::Client,
    config: Config,
    mut events: mpsc::Receiver<Event>,
    mut shutdown: oneshot::Receiver<()>,
    dropped: Arc<AtomicUsize>,
) {
    let (output, spans) = mpsc::channel(2048);
    let project = async move {
        let mut traces = Traces::default();
        let mut sweep = time::interval(Duration::from_secs(60));
        let mut stopping = false;
        loop {
            tokio::select! {
                _ = &mut shutdown, if !stopping => {
                    events.close();
                    stopping = true;
                }
                _ = sweep.tick() => {
                    let expired_runs = traces.expire(Instant::now(), std::time::SystemTime::now(), &output);
                    let affected_events = dropped.swap(0, Ordering::Relaxed);
                    if expired_runs > 0 || affected_events > 0 {
                        tracing::warn!(target: LOG_TARGET, expired_runs, affected_events, "OTel telemetry data incomplete");
                    }
                }
                next = events.recv() => match next {
                    Some(event) => {
                        if !traces.apply(event, &output) {
                            dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    None => break,
                }
            }
        }
        let affected_events = dropped.swap(0, Ordering::Relaxed);
        let dropped_spans = traces.close(&output, std::time::SystemTime::now());
        if affected_events > 0 || dropped_spans > 0 {
            tracing::warn!(target: LOG_TARGET, affected_events, dropped_spans, "OTel telemetry data incomplete at shutdown");
        }
    };
    tokio::join!(project, export::send(client, config, spans));
}
