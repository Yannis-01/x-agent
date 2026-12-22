//! Cordis adapter for memory statistics.

use std::{convert::Infallible, io, sync::Arc, time::Duration};

use context_management_contracts::memory::{
    MemoryDeleteEvent, MemoryRecallEvent, MemoryStatsService, MemoryWriteEvent,
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
use fs_contracts::services::FileSystemService;
use tracing::warn;

use crate::memory_stats::{MemoryStatsConfig, MemoryStatsStore};

/// Cordis component publishing the shared memory statistics service.
pub struct MemoryStatsPlugin;

impl Plugin for MemoryStatsPlugin {
    type Config = MemoryStatsConfig;
    type Input = MemoryStatsConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryStatsService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        if config.flush_interval.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "memory stats flush interval must be positive",
            ));
        }
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<FileSystemService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let store = MemoryStatsStore::new(config.clone());

        let recall_store = store.clone();
        context
            .on(
                Listener::<MemoryRecallEvent>::observer_sync(move |_, envelope| {
                    let payload = envelope.properties;
                    recall_store.record_recall(
                        &payload.memory_dir,
                        &payload.filename,
                        &payload.source,
                    );
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;

        let delete_store = store.clone();
        context
            .on(
                Listener::<MemoryDeleteEvent>::observer_sync(move |_, envelope| {
                    let payload = envelope.properties;
                    if let Err(error) =
                        delete_store.remove_memory_stat(&payload.memory_dir, &payload.filename)
                    {
                        agent_telemetry::event!(Warn, "memory_stats_delete_cleanup_failed");
                        warn!(error = %error.kind(), "memory_stats_delete_cleanup_failed");
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;

        let write_store = store.clone();
        context
            .on(
                Listener::<MemoryWriteEvent>::observer_sync(move |_, envelope| {
                    let payload = envelope.properties;
                    write_store.sync_after_write(&payload.memory_dir);
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;

        context
            .provide(Arc::new(MemoryStatsService::new(Box::new(store.clone()))))
            .map_err(io::Error::other)?;

        let flush_store = store.clone();
        let interval = config.flush_interval;
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let task = context
            .spawn_task(run_flush_loop(flush_store.clone(), interval, async move {
                let _ = stopped.wait_for(|value| *value).await;
            }))
            .map_err(io::Error::other)?;
        context
            .defer("memory stats flush", move || async move {
                let _ = stop.send(true);
                let _ = task.join().await;
                let _ = flush_store.flush_all_buffers();
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

async fn run_flush_loop(
    store: MemoryStatsStore,
    interval: Duration,
    stop: impl std::future::Future<Output = ()> + Send,
) {
    tokio::pin!(stop);
    let mut ticker = tokio::time::interval(interval);
    let _ = ticker.tick().await;
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = ticker.tick() => {
                let _ = store.flush_all_buffers();
            }
        }
    }
}
