//! Cordis adapter for the FTS5 memory index provider.

use std::{convert::Infallible, io, sync::Arc};

use context_management_contracts::memory::{
    MemoryDeleteEvent, MemoryIndex, MemoryIndexService, MemoryWriteEvent,
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext};
use fs_contracts::services::FileSystemService;
use tracing::{debug, warn};

use crate::memory_index_fts5::Fts5Index;

/// Cordis component registering the FTS5 implementation into `memory-index`.
pub struct MemoryIndexFts5Plugin;

impl Plugin for MemoryIndexFts5Plugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "memory-index-fts5"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<MemoryIndexService>()
            .require::<FileSystemService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let service = context
            .service_snapshot::<MemoryIndexService>()
            .map_err(io::Error::other)?;
        let index = Arc::new(Fts5Index::new());
        let implementation: Arc<dyn MemoryIndex> = index.clone();
        service
            .register_index(implementation)
            .map_err(io::Error::other)?;

        let write_index = Arc::clone(&index);
        context
            .on(
                Listener::<MemoryWriteEvent>::observer_sync(move |_, envelope| {
                    let payload = envelope.properties;
                    if let Err(error) = write_index.insert_memory(
                        &payload.memory_dir,
                        &payload.filename,
                        Some(&payload.memory_type),
                    ) {
                        agent_telemetry::event!(Warn, "memory_index_write_sync_failed");
                        warn!(error = %error.kind(), "memory_index_write_sync_failed");
                    } else {
                        agent_telemetry::event!(Debug, "memory_index_write_synced");
                        debug!("memory_index_write_synced");
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;

        let delete_index = Arc::clone(&index);
        context
            .on(
                Listener::<MemoryDeleteEvent>::observer_sync(move |_, envelope| {
                    let payload = envelope.properties;
                    if let Err(error) =
                        delete_index.delete_memory(&payload.memory_dir, &payload.filename)
                    {
                        agent_telemetry::event!(Warn, "memory_index_delete_sync_failed");
                        warn!(error = %error.kind(), "memory_index_delete_sync_failed");
                    } else {
                        agent_telemetry::event!(Debug, "memory_index_delete_synced");
                        debug!("memory_index_delete_synced");
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;

        let unregister_service = Arc::clone(&service);
        let unregister_index: Arc<dyn MemoryIndex> = index;
        context
            .defer("memory index fts5 unregister", move || async move {
                let _ = unregister_service.unregister_index(&unregister_index);
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}
