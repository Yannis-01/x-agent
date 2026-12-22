//! Cordis adapter for memory-migration.

use std::{convert::Infallible, io, sync::Arc};

use context_management_contracts::memory::{
    MemoryFirstRecallEvent, MemoryMigrationApi, MemoryMigrationService,
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
use fs_contracts::services::FileSystemService;
use tracing::{debug, warn};

use crate::memory_migration::{MemoryMigration, MemoryMigrationConfig};

/// Cordis component publishing memory migration.
pub struct MemoryMigrationPlugin;

impl Plugin for MemoryMigrationPlugin {
    type Config = MemoryMigrationConfig;
    type Input = MemoryMigrationConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryMigrationService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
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
        let migration = Arc::new(MemoryMigration::new(config.clone()));
        let listener_migration = Arc::clone(&migration);
        context
            .on(
                Listener::<MemoryFirstRecallEvent>::observer_sync(move |_, envelope| {
                    let payload = envelope.properties;
                    match listener_migration.migrate_contextfs_to_legacy(&payload.memory_dir, false)
                    {
                        Ok(report) => {
                            agent_telemetry::event!(Debug, "memory_migration_completed");
                            debug!(
                                migrated = report.migrated_count,
                                skipped = report.skipped_count,
                                errors = report.errors.len(),
                                "memory_migration_completed"
                            );
                        }
                        Err(error) => {
                            agent_telemetry::event!(Warn, "memory_migration_failed");
                            warn!(error = %error.kind(), "memory_migration_failed");
                        }
                    }
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;
        context
            .provide(Arc::new(MemoryMigrationService::new(Box::new(
                (*migration).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
