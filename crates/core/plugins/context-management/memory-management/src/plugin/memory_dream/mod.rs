//! Cordis adapter for memory-dream.
//!
//! Wires settings projection, public events, turn-end triggers and the periodic
//! background scheduler, then publishes the dream service.

use std::{convert::Infallible, io, sync::Arc};

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration};
use context_management_contracts::memory::{
    MemoryDreamService, MemoryStatsService, MemoryWriteEvent, MemoryWritePayload,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{Context, Event, InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::lifecycle::LaunchContextService;
use core_runtime_services::public_events::{
    EventDelivery, EventMapping, PublicEventMappingService,
};
use core_wire::events::dream::{
    EventDreamAbortedProperties, EventDreamCompletedProperties, EventDreamFailedProperties,
    EventDreamProgressProperties, EventDreamStartedProperties,
};
use fs_contracts::services::FileSystemService;
use subagent_contracts::SubagentService;
use tracing::{debug, warn};

use crate::memory_dream::{
    DreamConfig, DreamEventEmitter, MemoryDream,
    events::{
        DreamAbortedEvent, DreamCompletedEvent, DreamFailedEvent, DreamProgressEvent,
        DreamStartedEvent, format_rfc3339_ms, public_envelope,
    },
};
use crate::memory_extraction::{ExtractionForkGuard, ExtractionKind};

mod executor;
mod listeners;
pub mod scheduler;

/// Settings registrant name.
pub const REGISTRANT: &str = "memory_dream";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}

struct ContextDreamEvents {
    context: Context,
}

impl DreamEventEmitter for ContextDreamEvents {
    fn emit_write(&self, memory_dir: &str, filename: &str, memory_type: &str) {
        if self
            .context
            .emit::<MemoryWriteEvent>(crate::event_envelope::envelope_for::<MemoryWriteEvent, _>(
                MemoryWritePayload {
                    memory_dir: memory_dir.to_owned(),
                    filename: filename.to_owned(),
                    memory_type: memory_type.to_owned(),
                },
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_dream_write_event_dispatch_failed");
            debug!("memory_dream_write_event_dispatch_failed");
        }
    }
    fn emit_started(&self, properties: EventDreamStartedProperties) {
        let timestamp = format_rfc3339_ms(now_ms());
        let session_id = properties.session_id.clone();
        let envelope =
            public_envelope(DreamStartedEvent::NAME, &timestamp, &session_id, properties);
        if self.context.emit::<DreamStartedEvent>(envelope).is_err() {
            agent_telemetry::event!(Debug, "memory_dream_started_event_dispatch_failed");
            debug!("memory_dream_started_event_dispatch_failed");
        }
    }
    fn emit_progress(&self, properties: EventDreamProgressProperties) {
        let timestamp = format_rfc3339_ms(now_ms());
        let session_id = properties.session_id.clone();
        let envelope = public_envelope(
            DreamProgressEvent::NAME,
            &timestamp,
            &session_id,
            properties,
        );
        if self.context.emit::<DreamProgressEvent>(envelope).is_err() {
            agent_telemetry::event!(Debug, "memory_dream_progress_event_dispatch_failed");
            debug!("memory_dream_progress_event_dispatch_failed");
        }
    }
    fn emit_completed(&self, properties: EventDreamCompletedProperties) {
        let timestamp = format_rfc3339_ms(now_ms());
        let session_id = properties.session_id.clone();
        let envelope = public_envelope(
            DreamCompletedEvent::NAME,
            &timestamp,
            &session_id,
            properties,
        );
        if self.context.emit::<DreamCompletedEvent>(envelope).is_err() {
            agent_telemetry::event!(Debug, "memory_dream_completed_event_dispatch_failed");
            debug!("memory_dream_completed_event_dispatch_failed");
        }
    }
    fn emit_failed(&self, properties: EventDreamFailedProperties) {
        let timestamp = format_rfc3339_ms(now_ms());
        let session_id = properties.session_id.clone();
        let envelope = public_envelope(DreamFailedEvent::NAME, &timestamp, &session_id, properties);
        if self.context.emit::<DreamFailedEvent>(envelope).is_err() {
            agent_telemetry::event!(Debug, "memory_dream_failed_event_dispatch_failed");
            debug!("memory_dream_failed_event_dispatch_failed");
        }
    }
    fn emit_aborted(&self, properties: EventDreamAbortedProperties) {
        let timestamp = format_rfc3339_ms(now_ms());
        let session_id = properties.session_id.clone();
        let envelope =
            public_envelope(DreamAbortedEvent::NAME, &timestamp, &session_id, properties);
        if self.context.emit::<DreamAbortedEvent>(envelope).is_err() {
            agent_telemetry::event!(Debug, "memory_dream_aborted_event_dispatch_failed");
            debug!("memory_dream_aborted_event_dispatch_failed");
        }
    }
}

/// Field registration owned by memory-dream.
///
/// `autoMemoryEnabled` is owned by `memory_workspace`; registering it again
/// would make the whole registration fail and hide `autoDreamEnabled` from the
/// settings projection.
pub fn field_registration() -> Registration {
    Registration::new(REGISTRANT, [FieldSpec::boolean("autoDreamEnabled")])
}

fn register_public_events(context: &PluginRunContext, registry: &PublicEventMappingService) {
    let mappings = vec![
        EventMapping::<DreamStartedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<DreamProgressEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<DreamCompletedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<DreamFailedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<DreamAbortedEvent>::envelope_typed(EventDelivery::Instance).into(),
    ];
    if let Err(error) = registry.register(context, mappings) {
        agent_telemetry::event!(Warn, "memory_dream_public_event_register_failed");
        warn!(error = ?error, "memory_dream_public_event_register_failed");
    }
}

/// Cordis component publishing dream consolidation.
pub struct MemoryDreamPlugin;

impl Plugin for MemoryDreamPlugin {
    type Config = DreamConfig;
    type Input = DreamConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryDreamService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<MemoryStatsService>()
            .optional::<SettingsProvider>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SessionService>()
            .optional::<TranscriptService>()
            .optional::<SubagentService>()
            .optional::<LaunchContextService>()
            .optional::<PublicEventMappingService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let provider = context.service_snapshot::<SettingsProvider>().ok();
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>()
            && let Err(error) = registry.register_fields(field_registration())
        {
            agent_telemetry::event!(Warn, "memory_dream_settings_registration_failed");
            warn!(error = %error, "memory_dream_settings_registration_failed");
        }
        let non_interactive = context
            .service_snapshot::<LaunchContextService>()
            .map(|launch| launch.is_non_interactive())
            .unwrap_or(false);
        let mut resolved = config.clone();
        resolved.headless = non_interactive;
        resolved = crate::memory_dream::read_dream_config(provider.as_deref(), &resolved).await;
        let sessions = context.service_snapshot::<SessionService>().ok();
        crate::plugin::memory_extraction::register_extraction_guard(
            &context,
            ExtractionKind::Dream,
            Arc::new(ExtractionForkGuard::new()),
            sessions.clone(),
        )?;
        let transcripts = context.service_snapshot::<TranscriptService>().ok();
        let mut workspace =
            MemoryDream::new(resolved).with_event_emitter(Arc::new(ContextDreamEvents {
                context: context.context().clone(),
            }));
        if let Ok(stats) = context.service_snapshot::<MemoryStatsService>() {
            workspace = workspace.with_stats_service(stats);
        }
        let workspace = Arc::new(workspace);
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            register_public_events(&context, &registry);
        }
        let executor = context
            .service_snapshot::<SubagentService>()
            .ok()
            .map(|subagent| {
                Arc::new(executor::SubagentDreamExecutor {
                    subagent,
                    sessions: sessions.clone(),
                })
            });
        let schedule_deps = scheduler::DreamScheduleDeps {
            workspace: Arc::clone(&workspace),
            provider,
            sessions,
            transcripts,
            executor,
        };
        listeners::register_turn_listener(&context, schedule_deps.clone(), non_interactive)?;
        scheduler::register_scheduler(&context, schedule_deps, non_interactive)?;
        context
            .provide(Arc::new(MemoryDreamService::new(Box::new(
                (*workspace).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
