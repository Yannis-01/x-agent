//! Cordis adapter for memory-eliminate.

use std::{convert::Infallible, io, sync::Arc};

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration};
use context_management_contracts::memory::{
    MemoryDeleteEvent, MemoryDeletePayload, MemoryEliminateApi, MemoryEliminateService,
    MemoryStatsService,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::{SessionStartEvent, SessionStartPayload};
use cordis_plugin_sdk::{
    Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use fs_contracts::services::FileSystemService;
use tracing::warn;

use crate::memory_eliminate::{
    MemoryEliminate, MemoryEliminateEventEmitter, default_memory_dir, is_auto_memory_enabled,
    read_auto_memory_setting, read_eviction_config,
};

/// Settings registrant name.
pub const REGISTRANT: &str = "memory_eliminate";

struct ContextEmitter {
    context: Context,
}

impl MemoryEliminateEventEmitter for ContextEmitter {
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        if self
            .context
            .emit::<MemoryDeleteEvent>(crate::event_envelope::envelope_for::<MemoryDeleteEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Warn, "memory_eliminate_delete_event_dispatch_failed");
            warn!("memory_eliminate_delete_event_dispatch_failed");
        }
    }
}

/// Field registration for `autoMemoryEviction`.
pub fn field_registration() -> Registration {
    Registration::new(
        REGISTRANT,
        [FieldSpec::object("autoMemoryEviction").properties([
            FieldSpec::integer("maxAgeDays"),
            FieldSpec::integer("minRecallCount"),
            FieldSpec::integer("protectionDays"),
            FieldSpec::integer("maxFiles"),
        ])],
    )
}

/// Cordis component publishing memory elimination.
pub struct MemoryEliminatePlugin;

impl Plugin for MemoryEliminatePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryEliminateService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .require::<MemoryStatsService>()
            .optional::<SettingsProvider>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let stats = context
            .service_snapshot::<MemoryStatsService>()
            .map_err(io::Error::other)?;
        let provider = context.service_snapshot::<SettingsProvider>().ok();
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>()
            && let Err(error) = registry.register_fields(field_registration())
        {
            agent_telemetry::event!(Warn, "memory_eliminate_settings_registration_failed");
            warn!(error = %error, "memory_eliminate_settings_registration_failed");
        }
        let config = read_eviction_config(provider.as_deref()).await;
        let eliminate = Arc::new(MemoryEliminate::new(
            config,
            Some(stats),
            Arc::new(ContextEmitter {
                context: context.context().clone(),
            }),
        ));
        if let Ok(sessions) = context.service_snapshot::<SessionService>() {
            let listener_eliminate = Arc::clone(&eliminate);
            let listener_provider = provider.clone();
            let listener_sessions = Some(sessions);
            context
                .on(Listener::<SessionStartEvent>::observer(
                    move |_, payload: SessionStartPayload| {
                        let eliminate = Arc::clone(&listener_eliminate);
                        let provider = listener_provider.clone();
                        let sessions = listener_sessions.clone();
                        async move {
                            let Some(sessions) = sessions else {
                                return Ok(());
                            };
                            let Ok(cwd) = sessions.api.get_cwd(&payload.session_id) else {
                                return Ok(());
                            };
                            let settings = read_auto_memory_setting(provider.as_deref()).await;
                            if !is_auto_memory_enabled(settings) {
                                return Ok(());
                            }
                            let config = read_eviction_config(provider.as_deref()).await;
                            eliminate.update_eviction_config(config);
                            let directory = default_memory_dir(&cwd.to_string_lossy());
                            eliminate.trigger_auto_eviction(&directory);
                            Ok(())
                        }
                    },
                )
                .options(ListenerOptions::global()))
                .map_err(io::Error::other)?;
        }
        context
            .provide(Arc::new(MemoryEliminateService::new(Box::new(
                (*eliminate).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
