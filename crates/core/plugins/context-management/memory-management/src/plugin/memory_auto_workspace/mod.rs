//! Cordis adapter for memory-auto-workspace.
//!
//! 遥测经 tracing 固定事件名与字段承载（如 `auto_gate`）。

use std::{convert::Infallible, io, sync::Arc, time::Duration};

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration};
use context_management_contracts::context::context_prompt::PromptSection;
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPromptService,
};
use context_management_contracts::memory::{
    MemoryAutoWorkspaceService, MemoryDeleteEvent, MemoryDeletePayload, MemoryEliminateService,
    MemoryStatsService, MemoryWorkspaceService, MemoryWriteEvent, MemoryWritePayload,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageHead, MessageHeadExt,
};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::lifecycle::LaunchContextService;
use fs_contracts::services::FileSystemService;
use subagent_contracts::SubagentService;
use tracing::{debug, warn};

use crate::memory_auto_workspace::tracker::Trackers;
use crate::memory_auto_workspace::{
    AutoWorkspaceConfig, MemoryAutoWorkspace, MemoryAutoWorkspaceEventEmitter,
    SessionSystemMessageEmitter, read_workspace_config, session_start_inject,
};
use crate::memory_extraction::{ExtractionForkGuard, ExtractionKind};

mod executor;
mod listeners;

/// Context-prompt section name for auto memory.
pub const MEMORY_SECTION_NAME: &str = "memory";
/// Context-prompt section priority.
pub const MEMORY_SECTION_PRIORITY: u32 = 100_u32;
/// Settings registrant name.
pub const REGISTRANT: &str = "memory_auto_workspace";

struct ContextEmitter {
    context: Context,
}

impl MemoryAutoWorkspaceEventEmitter for ContextEmitter {
    fn emit_write(&self, payload: MemoryWritePayload) {
        if self
            .context
            .emit::<MemoryWriteEvent>(crate::event_envelope::envelope_for::<MemoryWriteEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_auto_workspace_write_event_dispatch_failed");
            debug!("memory_auto_workspace_write_event_dispatch_failed");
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
            agent_telemetry::event!(Debug, "memory_auto_workspace_delete_event_dispatch_failed");
            debug!("memory_auto_workspace_delete_event_dispatch_failed");
        }
    }
}

struct ContextMessageEmitter {
    sessions: Option<Arc<SessionService>>,
}

impl SessionSystemMessageEmitter for ContextMessageEmitter {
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
                agent_telemetry::event!(Warn, "memory_auto_workspace_system_message_failed");
                warn!(
                    target: "codeagent_memory_auto_workspace",
                    error_kind = ?error,
                    "memory_auto_workspace_system_message_failed"
                );
            }
        })
    }
}

fn field_registration() -> Registration {
    Registration::new(
        REGISTRANT,
        [
            FieldSpec::boolean("memoryExtractEnabled"),
            FieldSpec::integer("memoryExtractInterval"),
            FieldSpec::object("autoMemoryGate").properties([
                FieldSpec::boolean("adaptiveGateEnabled"),
                FieldSpec::boolean("ordinaryTurnExtractionEnabled"),
                FieldSpec::boolean("compactHardAttemptEnabled"),
                FieldSpec::integer("cooldownMs"),
                FieldSpec::number("contextPressureRatio"),
                FieldSpec::integer("toolCallsBetweenExtractions"),
                FieldSpec::integer("compactBarrierTimeoutMs"),
                FieldSpec::number("normalDeltaRatio"),
                FieldSpec::number("highDeltaRatio"),
                FieldSpec::integer("normalDeltaTokensCap"),
                FieldSpec::integer("highDeltaTokensCap"),
            ]),
        ],
    )
}

/// Cordis component publishing auto workspace memory.
pub struct MemoryAutoWorkspacePlugin;

impl Plugin for MemoryAutoWorkspacePlugin {
    type Config = AutoWorkspaceConfig;
    type Input = AutoWorkspaceConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryAutoWorkspaceService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .require::<MemoryStatsService>()
            .optional::<MemoryEliminateService>()
            .optional::<ContextPromptService>()
            .optional::<SettingsProvider>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SessionService>()
            .optional::<ContextAttachmentsService>()
            .optional::<SubagentService>()
            .optional::<MemoryWorkspaceService>()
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
        let stats = context
            .service_snapshot::<MemoryStatsService>()
            .map_err(io::Error::other)?;
        let provider = context.service_snapshot::<SettingsProvider>().ok();
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>()
            && let Err(error) = registry.register_fields(field_registration())
        {
            agent_telemetry::event!(Warn, "memory_auto_workspace_settings_registration_failed");
            warn!(error = %error, "memory_auto_workspace_settings_registration_failed");
        }
        let mut resolved = config.clone();
        if let Ok(launch) = context.service_snapshot::<LaunchContextService>() {
            resolved.headless = launch.is_non_interactive();
        }
        resolved = read_workspace_config(provider.as_deref(), &resolved).await;
        let sessions = context.service_snapshot::<SessionService>().ok();
        crate::plugin::memory_extraction::register_extraction_guard(
            &context,
            ExtractionKind::Workspace,
            Arc::new(ExtractionForkGuard::new()),
            sessions.clone(),
        )?;
        let eliminate = context.service_snapshot::<MemoryEliminateService>().ok();
        let workspace = Arc::new(
            MemoryAutoWorkspace::new(resolved)
                .with_event_emitter(Arc::new(ContextEmitter {
                    context: context.context().clone(),
                }))
                .with_message_emitter(Arc::new(ContextMessageEmitter {
                    sessions: sessions.clone(),
                }))
                .with_services(eliminate.clone(), Some(stats)),
        );
        if let Ok(prompt) = context.service_snapshot::<ContextPromptService>() {
            register_prompt_section(
                &context,
                &prompt,
                Arc::clone(&workspace),
                provider.clone(),
                sessions.clone(),
                eliminate,
            )?;
        }
        let executor = context
            .service_snapshot::<SubagentService>()
            .ok()
            .map(|subagent| Arc::new(executor::SubagentForkExecutor { subagent }));
        let trackers = Arc::new(Trackers::default());
        listeners::register_turn_listeners(
            &context,
            Arc::clone(&workspace),
            provider,
            sessions,
            executor,
            Arc::clone(&trackers),
        )?;
        context
            .provide(Arc::new(MemoryAutoWorkspaceService::new(Box::new(
                (*workspace).clone(),
            ))))
            .map_err(io::Error::other)?;
        let deferred_workspace = Arc::clone(&workspace);
        context
            .defer("memory auto workspace state", move || async move {
                for tracker in trackers.all() {
                    tracker.drain(Duration::from_secs(60)).await;
                }
                let _ = deferred_workspace;
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

fn register_prompt_section(
    context: &PluginRunContext,
    prompt: &Arc<ContextPromptService>,
    workspace: Arc<MemoryAutoWorkspace>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    eliminate: Option<Arc<MemoryEliminateService>>,
) -> io::Result<()> {
    let section = PromptSection::from_fn(
        MEMORY_SECTION_NAME,
        MEMORY_SECTION_PRIORITY,
        true,
        move |opts| {
            let workspace = Arc::clone(&workspace);
            let provider = provider.clone();
            let sessions = sessions.clone();
            let eliminate = eliminate.clone();
            let session_id = opts.session_id.clone();
            Box::pin(async move {
                let Some(sessions) = sessions else {
                    return String::new();
                };
                let Ok(cwd) = sessions.api.get_cwd(&session_id) else {
                    return String::new();
                };
                let directory = cwd.to_string_lossy().into_owned();
                let fresh = read_workspace_config(provider.as_deref(), &workspace.config()).await;
                workspace.update_config(fresh);
                let memory_dir = workspace.memory_dir_for_directory(&directory);
                if let Some(eliminate) = eliminate {
                    eliminate.trigger_auto_eviction(&memory_dir);
                }
                session_start_inject(&memory_dir, workspace.config().auto_memory_enabled)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            })
        },
    );
    match prompt.api.register_section(section) {
        Ok(handle) => {
            let prompt = Arc::clone(prompt);
            context
                .defer("memory auto workspace section", move || async move {
                    if let Err(error) = prompt.api.unregister_section(handle) {
                        agent_telemetry::event!(
                            Warn,
                            "memory_auto_workspace_section_unregister_failed",
                        );
                        warn!(
                            error = ?error,
                            "memory_auto_workspace_section_unregister_failed"
                        );
                    }
                    Ok::<_, Infallible>(())
                })
                .map_err(io::Error::other)?;
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "memory_auto_workspace_section_register_failed");
            warn!(error = ?error, "memory_auto_workspace_section_register_failed");
        }
    }
    Ok(())
}
