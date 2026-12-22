//! Cordis adapter for memory-agents.

use std::{convert::Infallible, io, sync::Arc};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::SettingsValue;
use context_management_contracts::context::context_prompt::PromptSection;
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::memory::{
    MemoryAgentsService, MemoryDeleteEvent, MemoryDeletePayload,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use fs_contracts::services::FileSystemService;
use tracing::warn;

use crate::memory_agents::{MemoryAgents, MemoryAgentsConfig, MemoryAgentsEventEmitter};

/// Context-prompt section name for agent memory guidance.
pub const AGENT_MEMORY_SECTION_NAME: &str = "agent_memory";
/// Context-prompt section priority.
pub const AGENT_MEMORY_SECTION_PRIORITY: u32 = 120_u32;

struct ContextEmitter {
    context: Context,
}

impl MemoryAgentsEventEmitter for ContextEmitter {
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        if self
            .context
            .emit::<MemoryDeleteEvent>(crate::event_envelope::envelope_for::<MemoryDeleteEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Warn, "memory_agents_delete_event_dispatch_failed");
            warn!("memory_agents_delete_event_dispatch_failed");
        }
    }
}

/// Cordis component publishing agent memory.
pub struct MemoryAgentsPlugin;

impl Plugin for MemoryAgentsPlugin {
    type Config = MemoryAgentsConfig;
    type Input = MemoryAgentsConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryAgentsService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<ContextPromptService>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let mut resolved = config.clone();
        if resolved.auto_memory_enabled
            && let Ok(provider) = context.service_snapshot::<SettingsProvider>()
            && let Ok(layer) = provider.read_user().await
            && let Some(value) = layer
                .values
                .as_ref()
                .and_then(|document| document.get("autoMemoryEnabled"))
                .and_then(SettingsValue::as_bool)
        {
            resolved.auto_memory_enabled = value;
        }
        let agents = Arc::new(MemoryAgents::new(resolved).with_event_emitter(Arc::new(
            ContextEmitter {
                context: context.context().clone(),
            },
        )));
        if let Ok(prompt) = context.service_snapshot::<ContextPromptService>() {
            let render_agents = Arc::clone(&agents);
            let section = PromptSection::from_fn(
                AGENT_MEMORY_SECTION_NAME,
                AGENT_MEMORY_SECTION_PRIORITY,
                true,
                move |_opts| {
                    let render_agents = Arc::clone(&render_agents);
                    Box::pin(async move {
                        crate::memory_agents::agents::agent_memory_section_text(&render_agents)
                    })
                },
            );
            match prompt.api.register_section(section) {
                Ok(handle) => {
                    context
                        .defer("memory-agents section", move || async move {
                            if let Err(error) = prompt.api.unregister_section(handle) {
                                agent_telemetry::event!(
                                    Warn,
                                    "memory_agents_section_unregister_failed",
                                );
                                warn!(error = ?error, "memory_agents_section_unregister_failed");
                            }
                            Ok::<_, Infallible>(())
                        })
                        .map_err(io::Error::other)?;
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "memory_agents_section_register_failed");
                    warn!(error = ?error, "memory_agents_section_register_failed");
                }
            }
        }
        context
            .provide(Arc::new(MemoryAgentsService::new(Box::new(
                (*agents).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
