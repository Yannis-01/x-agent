//! Cordis adapter for memory-workspace.

use std::{convert::Infallible, io, sync::Arc};

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentLoopStartEvent, LoopPromptArgs, LoopPromptWaterfall,
};
use configuration_and_feature_flags_contracts::services::{
    ConfigSchemaRegistry, FeatureFlagSdk, FeatureRegistry, SettingsProvider,
};
use context_management_contracts::{
    EventEnvelope, SessionEventEnvelope, SessionId,
    context::context_attachments::{
        AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSerializeService,
    },
    context::service::ContextAttachmentsService,
    context::service::context_attachments::AttachmentCollectEvent,
    memory::{
        AgentMemoryScope, MemoryDeleteEvent, MemoryDeletePayload, MemoryFirstRecallEvent,
        MemoryFirstRecallPayload, MemoryIndexService, MemoryRecallEvent, MemoryRecallPayload,
        MemoryRulesService, MemoryStatsService, MemoryWorkspaceService,
    },
    session::service::{SessionClosedEvent, SessionService},
    session::{AttachmentMessage, SessionError},
};
use cordis_plugin_sdk::{
    CallbackError, Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    Service,
};
use core_runtime_services::http_server::HttpServerService;
use fs_contracts::services::FileSystemService;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use tracing::{debug, warn};

use crate::memory_experience::is_main_query_source;
use crate::memory_workspace::{
    ATTACHMENT_INSTRUCTIONS, InstructionAttachmentSerializer, MemoryEventEmitter, MemorySettings,
    MemoryWorkspace, MemoryWorkspaceConfig,
    recall::{
        ATTACHMENT_CONDITIONAL_RULES, ATTACHMENT_NESTED_MEMORY, ATTACHMENT_RELEVANT_MEMORIES,
    },
};

struct ContextEmitter {
    context: Context,
}

impl MemoryEventEmitter for ContextEmitter {
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        if self
            .context
            .emit::<MemoryDeleteEvent>(crate::event_envelope::envelope_for::<MemoryDeleteEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_delete_event_dispatch_failed");
            debug!("memory_delete_event_dispatch_failed");
        }
    }

    fn emit_recall(&self, payload: MemoryRecallPayload) {
        if self
            .context
            .emit::<MemoryRecallEvent>(crate::event_envelope::envelope_for::<MemoryRecallEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_recall_event_dispatch_failed");
            debug!("memory_recall_event_dispatch_failed");
        }
    }

    fn emit_first_recall(&self, payload: MemoryFirstRecallPayload) {
        if self
            .context
            .emit::<MemoryFirstRecallEvent>(crate::event_envelope::envelope_for::<
                MemoryFirstRecallEvent,
                _,
            >(payload))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_first_recall_event_dispatch_failed");
            debug!("memory_first_recall_event_dispatch_failed");
        }
    }
}

struct MemoryAttachmentSerializer;

impl AttachmentSerializeService for MemoryAttachmentSerializer {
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
                    "memory attachment subtype {:?} has no text content",
                    attachment.subtype
                ))
            })?;
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
    }
}

fn register_listeners(
    context: &PluginRunContext,
    workspace: &Arc<MemoryWorkspace>,
    sessions: Option<Arc<SessionService>>,
    settings_provider: Option<Arc<SettingsProvider>>,
) -> io::Result<()> {
    register_agent_memory_observer(context, workspace)?;
    register_prompt_waterfall_listener(
        context,
        workspace,
        sessions.clone(),
        settings_provider.clone(),
    )?;
    register_attachment_collect_listener(context, workspace, sessions, settings_provider)?;
    register_session_closed_listener(context, workspace)?;
    Ok(())
}

fn register_prompt_waterfall_listener(
    context: &PluginRunContext,
    workspace: &Arc<MemoryWorkspace>,
    sessions: Option<Arc<SessionService>>,
    settings_provider: Option<Arc<SettingsProvider>>,
) -> io::Result<()> {
    let prompt_workspace = Arc::clone(workspace);
    context
        .on(
            Listener::<LoopPromptWaterfall>::around(move |_, args: LoopPromptArgs, next| {
                let workspace = Arc::clone(&prompt_workspace);
                let sessions = sessions.clone();
                let settings = settings_provider.clone();
                Box::pin(async move {
                    if let Some(sessions) = sessions
                        && let Ok(directory) = sessions.api.get_cwd(&args.session_id)
                    {
                        let directory_text = directory.to_string_lossy();
                        workspace
                            .resolve_directory_settings(settings.as_deref(), &directory_text)
                            .await;
                        workspace.start_relevant_memory_prefetch(
                            &args.session_id,
                            &directory_text,
                            &args.prompt.text,
                            &[],
                            core_contracts::CancellationToken::new(),
                        );
                    }
                    next.run(args).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_attachment_collect_listener(
    context: &PluginRunContext,
    workspace: &Arc<MemoryWorkspace>,
    sessions: Option<Arc<SessionService>>,
    settings_provider: Option<Arc<SettingsProvider>>,
) -> io::Result<()> {
    let collect_workspace = Arc::clone(workspace);
    context
        .on(Listener::<AttachmentCollectEvent>::mapper(
            move |_, mut payload: AttachmentCollectPayload| {
                let workspace = Arc::clone(&collect_workspace);
                let sessions = sessions.clone();
                let settings = settings_provider.clone();
                async move {
                    let session_id = payload.session_id.clone();
                    let directory = sessions
                        .as_ref()
                        .and_then(|sessions| sessions.api.get_cwd(&session_id).ok())
                        .map(|path| path.to_string_lossy().into_owned());
                    let mut prompt_text = String::new();
                    if let AttachmentCollectPhase::UserPromptSubmit { prompt } = &payload.phase {
                        prompt_text = prompt.text.clone();
                        if !prompt.text.trim().is_empty()
                            && let Some(directory) = directory.as_deref()
                        {
                            workspace
                                .resolve_directory_settings(settings.as_deref(), directory)
                                .await;
                            workspace.start_relevant_memory_prefetch(
                                &session_id,
                                directory,
                                &prompt.text,
                                &payload.messages,
                                payload.cancellation.clone(),
                            );
                        }
                    }
                    if is_main_query_source(&payload.query_source.0)
                        && let Some(directory) = directory.as_deref()
                    {
                        payload.attachments.extend(
                            workspace.collect_instruction_attachments_scoped(
                                &session_id,
                                directory,
                                false,
                            ),
                        );
                    }
                    match &payload.phase {
                        AttachmentCollectPhase::UserPromptSubmit { .. } => {
                            payload.attachments.extend(
                                workspace
                                    .take_ready_relevant_memories(&session_id, &payload.messages),
                            );
                            if let Some(directory) = directory.as_deref() {
                                payload.attachments.extend(
                                    workspace.collect_conditional_rule_attachments(
                                        &session_id,
                                        directory,
                                        &prompt_text,
                                        &payload.messages,
                                    ),
                                );
                            }
                        }
                        AttachmentCollectPhase::TurnStart { .. }
                        | AttachmentCollectPhase::TurnEnd { .. } => {
                            payload.attachments.extend(
                                workspace
                                    .take_ready_relevant_memories(&session_id, &payload.messages),
                            );
                            if let Some(directory) = directory.as_deref() {
                                payload.attachments.extend(
                                    workspace.collect_conditional_rule_attachments(
                                        &session_id,
                                        directory,
                                        "",
                                        &payload.messages,
                                    ),
                                );
                            }
                            if matches!(payload.phase, AttachmentCollectPhase::TurnEnd { .. }) {
                                workspace.finish_turn(&session_id);
                            }
                        }
                        AttachmentCollectPhase::ContextAssembly { .. } => {}
                    }
                    Ok(payload)
                }
            },
        )
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_session_closed_listener(
    context: &PluginRunContext,
    workspace: &Arc<MemoryWorkspace>,
) -> io::Result<()> {
    let closed_workspace = Arc::clone(workspace);
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                closed_workspace.reset_session(&session_id);
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

/// Bind each session to the agent memory scope of its active agent instance.
fn register_agent_memory_observer(
    context: &PluginRunContext,
    workspace: &Arc<MemoryWorkspace>,
) -> io::Result<()> {
    let observing = Arc::clone(workspace);
    context
        .on(
            Listener::<AgentLoopStartEvent>::observer(move |_, payload| {
                let workspace = Arc::clone(&observing);
                async move {
                    let session_id = payload.properties.session_id;
                    let agent = &payload.properties.agent_context;
                    match agent
                        .presenter
                        .memory
                        .as_deref()
                        .and_then(AgentMemoryScope::parse)
                    {
                        Some(scope) => {
                            workspace.record_agent_memory(&session_id, &agent.agent_type, scope);
                        }
                        None => workspace.forget_agent_memory(&session_id),
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_attachment_serializers(context: &PluginRunContext) {
    let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() else {
        return;
    };
    for subtype in [
        ATTACHMENT_RELEVANT_MEMORIES,
        ATTACHMENT_NESTED_MEMORY,
        ATTACHMENT_CONDITIONAL_RULES,
    ] {
        if attachments
            .api
            .register_attachment_serialize_service(subtype, Box::new(MemoryAttachmentSerializer))
            .is_err()
        {
            agent_telemetry::event!(Warn, "memory_attachment_serializer_register_failed");
            warn!(
                attachment_subtype = subtype,
                "memory_attachment_serializer_register_failed"
            );
        }
    }
    if attachments
        .api
        .register_attachment_serialize_service(
            ATTACHMENT_INSTRUCTIONS,
            Box::new(InstructionAttachmentSerializer),
        )
        .is_err()
    {
        warn!(
            attachment_subtype = ATTACHMENT_INSTRUCTIONS,
            "memory_attachment_serializer_register_failed"
        );
    }
}

async fn build_workspace(
    context: &PluginRunContext,
    index: Arc<MemoryIndexService>,
    stats: Arc<MemoryStatsService>,
    rules: Option<Arc<MemoryRulesService>>,
) -> Arc<MemoryWorkspace> {
    let mut settings = MemorySettings::default();
    if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
        crate::memory_workspace::settings::register_fields(&registry);
    }
    if let Ok(flags) = context.service_snapshot::<FeatureFlagSdk>() {
        settings.memory_layer_filter = flags.get_feature_value::<bool>("memory_layer_filter", true);
    }
    if let Ok(registry) = context.service_snapshot::<FeatureRegistry>() {
        registry.register_feature("memory_layer_filter", serde_json::json!(true));
    }
    let config = MemoryWorkspaceConfig {
        settings,
        remote_memory_base: crate::memory_workspace::env_access::var(
            "CODEAGENT3_REMOTE_MEMORY_DIR",
        )
        .is_some(),
        ..MemoryWorkspaceConfig::default()
    };
    let workspace = MemoryWorkspace::new(config)
        .with_services(index, stats)
        .with_event_emitter(Arc::new(ContextEmitter {
            context: context.context().clone(),
        }));
    let workspace = match rules {
        Some(rules) => workspace.with_rules_service(rules),
        None => workspace,
    };
    Arc::new(workspace)
}

/// Cordis component publishing workspace memory services.
pub struct MemoryWorkspacePlugin;

impl Plugin for MemoryWorkspacePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryWorkspaceService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .require::<MemoryIndexService>()
            .require::<MemoryStatsService>()
            .optional::<HttpServerService>()
            .optional::<ContextAttachmentsService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<FeatureFlagSdk>()
            .optional::<FeatureRegistry>()
            .optional::<SessionService>()
            .optional::<MemoryRulesService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let index = context
            .service_snapshot::<MemoryIndexService>()
            .map_err(io::Error::other)?;
        let stats = context
            .service_snapshot::<MemoryStatsService>()
            .map_err(io::Error::other)?;
        let sessions = context.service_snapshot::<SessionService>().ok();
        let settings_provider = context.service_snapshot::<SettingsProvider>().ok();
        let rules = context.service_snapshot::<MemoryRulesService>().ok();
        let workspace = build_workspace(&context, index, stats, rules).await;
        register_listeners(&context, &workspace, sessions, settings_provider.clone())?;
        register_attachment_serializers(&context);
        context
            .provide(Arc::new(MemoryWorkspaceService::new(Box::new(
                (*workspace).clone(),
            ))))
            .map_err(io::Error::other)?;
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context).map_err(io::Error::other)?;
            crate::memory_workspace::http::register(
                &context,
                &registrar,
                Arc::clone(&workspace),
                settings_provider,
            )?;
        }
        Ok(())
    }
}
