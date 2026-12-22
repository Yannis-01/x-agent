//! Cordis adapter for memory-auto-experience.

use std::{convert::Infallible, io, sync::Arc, time::Duration};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::memory::{
    MemoryAutoExperienceService, MemoryDeleteEvent, MemoryDeletePayload, MemoryError,
    MemoryExperienceService, MemoryWorkspaceService, MemoryWriteEvent, MemoryWritePayload,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageHead, MessageHeadExt,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::lifecycle::LaunchContextService;
use fs_contracts::services::FileSystemService;
use subagent_contracts::SubagentService;
use tracing::{debug, warn};

use crate::memory_auto_experience::tracker::Trackers;
use crate::memory_auto_experience::{
    AutoExperienceConfig, ExperienceIndexMaintainer, ExperienceSystemMessageEmitter,
    MemoryAutoExperience, MemoryWriteEmitter, read_auto_experience_config,
};
use crate::memory_extraction::{ExtractionForkGuard, ExtractionKind};

mod executor;
mod listeners;
mod transcript;

/// Settings registrant name.
pub const REGISTRANT: &str = "memory_auto_experience";

struct ContextEmitter {
    context: Context,
}

impl MemoryWriteEmitter for ContextEmitter {
    fn emit_write(&self, payload: MemoryWritePayload) {
        if self
            .context
            .emit::<MemoryWriteEvent>(crate::event_envelope::envelope_for::<MemoryWriteEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_auto_experience_write_event_dispatch_failed");
            debug!("memory_auto_experience_write_event_dispatch_failed");
        }
    }
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        if self
            .context
            .emit::<MemoryDeleteEvent>(crate::event_envelope::envelope_for::<MemoryDeleteEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_auto_experience_delete_event_dispatch_failed");
            debug!("memory_auto_experience_delete_event_dispatch_failed");
        }
    }
}

struct ContextMessageEmitter {
    sessions: Option<Arc<SessionService>>,
}

impl ExperienceSystemMessageEmitter for ContextMessageEmitter {
    fn append_system_message<'a>(
        &'a self,
        session_id: &'a str,
        subtype: &'a str,
        text: String,
    ) -> BoxFuture<'a, ()> {
        let sessions = self.sessions.clone();
        let session_id = session_id.to_owned();
        let subtype = subtype.to_owned();
        Box::pin(async move {
            let Some(sessions) = sessions else {
                return;
            };
            let mut body = ConversationMessage::new(vec![MessageBlock::Text { text }]);
            body.subtype = Some(subtype);
            body.head = MessageHead::new();
            let message = Message::System(body);
            let target = SessionId::from(session_id);
            if let Err(error) = sessions.api.append_message(&target, message, None).await {
                agent_telemetry::event!(Warn, "memory_auto_experience_system_message_failed");
                warn!(
                    target: "codeagent_memory_auto_experience",
                    error_kind = ?error,
                    "memory_auto_experience_system_message_failed"
                );
            }
        })
    }
}

struct ExperienceServiceMaintainer {
    service: Option<Arc<MemoryExperienceService>>,
}

impl ExperienceIndexMaintainer for ExperienceServiceMaintainer {
    fn rebuild(&self, memory_dir: &str) -> Result<(), MemoryError> {
        let Some(service) = self.service.as_ref() else {
            agent_telemetry::event!(Warn, "memory_auto_experience_index_service_unavailable");
            warn!(
                target: "codeagent_memory_auto_experience",
                "memory_auto_experience_index_service_unavailable"
            );
            return Ok(());
        };
        service.rebuild_index(memory_dir)?;
        service.rebuild_experience_index(memory_dir)?;
        Ok(())
    }
}

/// Cordis component publishing auto experience memory.
pub struct MemoryAutoExperiencePlugin;

impl Plugin for MemoryAutoExperiencePlugin {
    type Config = AutoExperienceConfig;
    type Input = AutoExperienceConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryAutoExperienceService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<MemoryExperienceService>()
            .optional::<MemoryWorkspaceService>()
            .optional::<SettingsProvider>()
            .optional::<SessionService>()
            .optional::<TranscriptService>()
            .optional::<SubagentService>()
            .optional::<LaunchContextService>()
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
        let mut resolved = config.clone();
        if let Ok(launch) = context.service_snapshot::<LaunchContextService>() {
            resolved.headless = launch.is_non_interactive();
        }
        resolved = read_auto_experience_config(provider.as_deref(), &resolved).await;
        let sessions = context.service_snapshot::<SessionService>().ok();
        crate::plugin::memory_extraction::register_extraction_guard(
            &context,
            ExtractionKind::Experience,
            Arc::new(ExtractionForkGuard::new()),
            sessions.clone(),
        )?;
        let transcripts = context.service_snapshot::<TranscriptService>().ok();
        let memory_workspace = context.service_snapshot::<MemoryWorkspaceService>().ok();
        let maintainer = Arc::new(ExperienceServiceMaintainer {
            service: context.service_snapshot::<MemoryExperienceService>().ok(),
        });
        let workspace = Arc::new(
            MemoryAutoExperience::new(resolved)
                .with_event_emitter(Arc::new(ContextEmitter {
                    context: context.context().clone(),
                }))
                .with_message_emitter(Arc::new(ContextMessageEmitter {
                    sessions: sessions.clone(),
                }))
                .with_maintainer(maintainer),
        );
        let executor = context
            .service_snapshot::<SubagentService>()
            .ok()
            .map(|subagent| Arc::new(executor::SubagentExperienceExecutor { subagent }));
        let trackers = Arc::new(Trackers::default());
        listeners::register_listeners(
            &context,
            Arc::clone(&workspace),
            provider,
            sessions,
            transcripts,
            memory_workspace,
            executor,
            Arc::clone(&trackers),
        )?;
        context
            .provide(Arc::new(MemoryAutoExperienceService::new(Box::new(
                (*workspace).clone(),
            ))))
            .map_err(io::Error::other)?;
        context
            .defer("memory auto experience state", move || async move {
                for tracker in trackers.all() {
                    tracker.drain(Duration::from_secs(60)).await;
                }
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}
