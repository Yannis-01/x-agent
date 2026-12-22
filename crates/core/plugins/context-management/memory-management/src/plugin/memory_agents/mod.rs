//! Cordis adapter for memory-agents.
//!
//! Per-agent memory guidance is injected into the active session as an
//! attachment on `AgentLoopStartEvent`. The global prompt section is not
//! registered because memory guidance is scoped to one agent instance.

use std::{
    collections::HashSet,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentDisposedEvent, AgentLoopStartEvent,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::SettingsValue;
use context_management_contracts::context::context_attachments::AttachmentSerializeService;
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::memory::{
    AgentMemoryScope, CustomAgentDefinition, MemoryAgentsService, MemoryDeleteEvent,
    MemoryDeletePayload,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, Message, SessionError,
};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::{
    CallbackError, Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    Service,
};
use fs_contracts::services::FileSystemService;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use tracing::warn;

use crate::memory_agents::{MemoryAgents, MemoryAgentsConfig, MemoryAgentsEventEmitter};

/// Attachment subtype carrying per-agent memory guidance.
pub const ATTACHMENT_AGENT_MEMORY: &str = "agent_memory";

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

struct AgentMemoryAttachmentSerializer;

impl AttachmentSerializeService for AgentMemoryAttachmentSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let text = attachment
            .content
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "agent memory attachment subtype {:?} has no text content",
                    attachment.subtype
                ))
            })?;
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
    }
}

type InjectionKey = (String, String, u64);

#[derive(Default)]
struct InjectionState {
    injected: Mutex<HashSet<InjectionKey>>,
}

impl InjectionState {
    fn claim(&self, key: &InjectionKey) -> bool {
        self.injected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.clone())
    }

    fn release(&self, key: &InjectionKey) {
        self.injected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key);
    }

    fn remove_session(&self, session_id: &str) {
        self.injected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(session, _, _)| session != session_id);
    }
}

fn env_auto_memory_disabled() -> bool {
    crate::memory_agents::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
        || crate::memory_agents::env_access::is_truthy("CODEAGENT3_SIMPLE")
        || (crate::memory_agents::env_access::is_truthy("CODEAGENT3_REMOTE")
            && crate::memory_agents::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none())
}

fn register_attachment_serializer(context: &PluginRunContext) {
    let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() else {
        return;
    };
    if attachments
        .api
        .register_attachment_serialize_service(
            ATTACHMENT_AGENT_MEMORY,
            Box::new(AgentMemoryAttachmentSerializer),
        )
        .is_err()
    {
        warn!(
            attachment_subtype = ATTACHMENT_AGENT_MEMORY,
            "memory_attachment_serializer_register_failed"
        );
    }
}

fn register_session_injection(
    context: &PluginRunContext,
    agents: Arc<MemoryAgents>,
    sessions: Option<Arc<SessionService>>,
) -> io::Result<()> {
    let state = Arc::new(InjectionState::default());
    let observing_state = Arc::clone(&state);
    context
        .on(
            Listener::<AgentLoopStartEvent>::observer(move |_, payload| {
                let agents = Arc::clone(&agents);
                let sessions = sessions.clone();
                let state = Arc::clone(&observing_state);
                async move {
                    if !agents.is_auto_memory_enabled() {
                        return Ok::<(), CallbackError>(());
                    }
                    let agent = &payload.properties.agent_context;
                    let Some(scope) = agent
                        .presenter
                        .memory
                        .as_deref()
                        .and_then(AgentMemoryScope::parse)
                    else {
                        return Ok::<(), CallbackError>(());
                    };
                    let Some(sessions) = sessions.as_deref() else {
                        warn!(
                            target: "codeagent_memory_agents",
                            "agent_memory_session_service_missing"
                        );
                        return Ok::<(), CallbackError>(());
                    };
                    let session_id = payload.properties.session_id.clone();
                    let key = (
                        session_id.to_string(),
                        agent.identity.agent_instance_id.to_string(),
                        agent.generation,
                    );
                    if !state.claim(&key) {
                        return Ok::<(), CallbackError>(());
                    }
                    let directory = match sessions.api.get_cwd(&session_id) {
                        Ok(path) => path.to_string_lossy().into_owned(),
                        Err(error) => {
                            state.release(&key);
                            warn!(
                                target: "codeagent_memory_agents",
                                error = ?error,
                                "agent_memory_cwd_unavailable"
                            );
                            return Ok::<(), CallbackError>(());
                        }
                    };
                    let definition = CustomAgentDefinition {
                        agent_type: agent.agent_type.clone(),
                        memory: Some(scope),
                        pending_snapshot_update: None,
                    };
                    if let Err(error) =
                        agents.initialize_agent_memory_snapshots(vec![definition], &directory)
                    {
                        warn!(
                            target: "codeagent_memory_agents",
                            error = %error,
                            "agent_memory_snapshot_init_failed"
                        );
                    }
                    let prompt =
                        match agents.load_agent_memory_prompt(&agent.agent_type, scope, &directory)
                        {
                            Ok(prompt) => prompt,
                            Err(error) => {
                                state.release(&key);
                                warn!(
                                    target: "codeagent_memory_agents",
                                    error = %error,
                                    "agent_memory_prompt_load_failed"
                                );
                                return Ok::<(), CallbackError>(());
                            }
                        };
                    let attachment =
                        AttachmentMessage::text(ATTACHMENT_AGENT_MEMORY, prompt).with_is_mute(true);
                    if let Err(error) = sessions
                        .api
                        .append_message(&session_id, Message::Attachment(attachment), None)
                        .await
                    {
                        state.release(&key);
                        warn!(
                            target: "codeagent_memory_agents",
                            error = ?error,
                            "agent_memory_attachment_append_failed"
                        );
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    let disposed_state = Arc::clone(&state);
    context
        .on(Listener::<AgentDisposedEvent>::observer(move |_, payload| {
            disposed_state.remove_session(&payload.properties.identity.session_id.to_string());
            async { Ok::<(), CallbackError>(()) }
        })
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let closed_state = state;
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                closed_state.remove_session(&session_id.to_string());
                async { Ok::<(), CallbackError>(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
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
            .optional::<ContextAttachmentsService>()
            .optional::<SessionService>()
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
        let auto_memory_setting = if let Ok(provider) =
            context.service_snapshot::<SettingsProvider>()
            && let Ok(layer) = provider.read_user().await
        {
            layer
                .values
                .as_ref()
                .and_then(|document| document.get("autoMemoryEnabled"))
                .and_then(SettingsValue::as_bool)
        } else {
            None
        };
        let resolved = crate::memory_agents::resolve_agents_config(
            config,
            auto_memory_setting,
            env_auto_memory_disabled(),
        );
        let agents = Arc::new(MemoryAgents::new(resolved).with_event_emitter(Arc::new(
            ContextEmitter {
                context: context.context().clone(),
            },
        )));
        register_attachment_serializer(&context);
        register_session_injection(
            &context,
            Arc::clone(&agents),
            context.service_snapshot::<SessionService>().ok(),
        )?;
        context
            .provide(Arc::new(MemoryAgentsService::new(Box::new(
                (*agents).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
