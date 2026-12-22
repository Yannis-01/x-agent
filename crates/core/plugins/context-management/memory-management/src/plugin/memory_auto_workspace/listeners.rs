//! Event listeners for memory-auto-workspace.

use std::{io, sync::Arc, time::Duration};

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSerializeService,
};
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::memory::{MemoryTranscriptMessage, TriggerSource};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::{AttachmentMessage, SessionError};
use context_management_contracts::session_management::compact::CompactCompletedArgs;
use context_management_contracts::session_management::service::compact::{
    CompactCompletedEvent, CompactPreCompactEvent,
};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use tracing::{debug, warn};

use super::executor::SubagentForkExecutor;
use crate::memory_auto_workspace::tracker::Trackers;
use crate::memory_auto_workspace::{
    MemoryAutoWorkspace, TurnEndRequest, read_workspace_config,
    session_memory::{
        ATTACHMENT_SESSION_MEMORY_PROMPT, SessionMemoryInjectionState, compact_session_notes,
        session_memory_prompt_attachment,
    },
    transcript::{raw_delta_for_session, session_messages_to_transcript},
};
use crate::memory_experience::is_main_query_source;

fn is_subagent_context(hook: &LoopLifecycleHook) -> bool {
    let context = &hook.payload.agent_context;
    context.agent_kind.is_some() || context.parent_agent_id.is_some()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}

/// Register all turn/compact/session listeners for auto-workspace.
pub(super) fn register_turn_listeners(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoWorkspace>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    executor: Option<Arc<SubagentForkExecutor>>,
    trackers: Arc<Trackers>,
) -> io::Result<()> {
    let injections = Arc::new(SessionMemoryInjectionState::default());
    register_turn_end_listener(
        context,
        Arc::clone(&workspace),
        provider.clone(),
        sessions.clone(),
        executor.clone(),
        Arc::clone(&trackers),
    )?;
    register_compact_pre_listener(
        context,
        Arc::clone(&workspace),
        provider.clone(),
        sessions.clone(),
        executor,
        Arc::clone(&trackers),
    )?;
    register_compact_completed_listener(context, Arc::clone(&workspace), sessions.clone())?;
    register_attachment_listeners(
        context,
        Arc::clone(&workspace),
        provider,
        Arc::clone(&injections),
    )?;
    register_session_closed_listener(context, workspace, trackers, injections)?;
    register_attachment_serializers(context);
    Ok(())
}

fn register_attachment_listeners(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoWorkspace>,
    provider: Option<Arc<SettingsProvider>>,
    injections: Arc<SessionMemoryInjectionState>,
) -> io::Result<()> {
    context
        .on(Listener::<AttachmentCollectEvent>::mapper(
            move |_, mut payload: AttachmentCollectPayload| {
                let workspace = Arc::clone(&workspace);
                let provider = provider.clone();
                let injections = Arc::clone(&injections);
                async move {
                    if matches!(
                        payload.phase,
                        AttachmentCollectPhase::UserPromptSubmit { .. }
                    ) && is_main_query_source(&payload.query_source.0)
                    {
                        let fresh =
                            read_workspace_config(provider.as_deref(), &workspace.config()).await;
                        let enabled = fresh.auto_memory_enabled;
                        workspace.update_config(fresh);
                        if enabled && injections.claim(payload.session_id.as_str()) {
                            payload
                                .attachments
                                .push(session_memory_prompt_attachment(None));
                        }
                    }
                    Ok(payload)
                }
            },
        )
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

struct SessionMemoryAttachmentSerializer;

impl AttachmentSerializeService for SessionMemoryAttachmentSerializer {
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
                    "session memory attachment subtype {:?} has no text content",
                    attachment.subtype
                ))
            })?;
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
    }
}

fn register_attachment_serializers(context: &PluginRunContext) {
    let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() else {
        return;
    };
    if attachments
        .api
        .register_attachment_serialize_service(
            ATTACHMENT_SESSION_MEMORY_PROMPT,
            Box::new(SessionMemoryAttachmentSerializer),
        )
        .is_err()
    {
        agent_telemetry::event!(
            Warn,
            "memory_auto_workspace_attachment_serializer_register_failed",
        );
        warn!(
            attachment_subtype = ATTACHMENT_SESSION_MEMORY_PROMPT,
            "memory_auto_workspace_attachment_serializer_register_failed"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn register_turn_end_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoWorkspace>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    executor: Option<Arc<SubagentForkExecutor>>,
    trackers: Arc<Trackers>,
) -> io::Result<()> {
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let workspace = Arc::clone(&workspace);
                let provider = provider.clone();
                let sessions = sessions.clone();
                let executor = executor.clone();
                let trackers = Arc::clone(&trackers);
                Box::pin(async move {
                    if matches!(args.stage, LoopLifecycleStage::AfterTurnEnd)
                        && !is_subagent_context(&args)
                    {
                        let session_id = args.session_id.to_string();
                        let directory = sessions
                            .as_ref()
                            .and_then(|service| service.api.get_cwd(&args.session_id).ok())
                            .map(|path| path.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let raw = raw_delta_for_session(
                            sessions.as_deref(),
                            &session_id,
                            &args.payload.turn.messages,
                        );
                        let pressure = args
                            .turn_usage
                            .as_ref()
                            .map(|usage| usage.prompt_tokens as f64 / 150_000.0_f64)
                            .unwrap_or(0.0_f64);
                        spawn_turn_extraction(
                            workspace, provider, executor, trackers, session_id, directory, raw,
                            pressure,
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

#[allow(clippy::too_many_arguments)]
fn spawn_turn_extraction(
    workspace: Arc<MemoryAutoWorkspace>,
    provider: Option<Arc<SettingsProvider>>,
    executor: Option<Arc<SubagentForkExecutor>>,
    trackers: Arc<Trackers>,
    session_id: String,
    directory: String,
    raw: Vec<MemoryTranscriptMessage>,
    pressure: f64,
) {
    let guard = trackers.get(&session_id).begin();
    let now = now_ms();
    tokio::spawn(async move {
        let _guard = guard;
        let Some(executor) = executor else {
            agent_telemetry::event!(Warn, "memory_auto_workspace_subagent_unavailable");
            warn!("memory_auto_workspace_subagent_unavailable");
            return;
        };
        let fresh = read_workspace_config(provider.as_deref(), &workspace.config()).await;
        workspace.update_config(fresh);
        let memory_dir = workspace.memory_dir_for_directory(&directory);
        let request = TurnEndRequest {
            session_id,
            directory,
            memory_dir,
            raw_delta: raw,
            context_pressure_ratio: pressure,
            trigger_source: TriggerSource::OrdinaryTurn,
            now_ms: now,
            is_subagent: false,
            signal: context_management_contracts::CancellationToken::new(),
        };
        if let Err(error) = workspace.run_turn_end(request, executor.as_ref()).await {
            agent_telemetry::event!(Warn, "memory_auto_workspace_turn_extraction_failed");
            warn!(
                target: "codeagent_memory_auto_workspace",
                error_kind = error.kind(),
                "memory_auto_workspace_turn_extraction_failed"
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn register_compact_pre_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoWorkspace>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    executor: Option<Arc<SubagentForkExecutor>>,
    trackers: Arc<Trackers>,
) -> io::Result<()> {
    context
        .on(
            Listener::<CompactPreCompactEvent>::around(move |_, payload, next| {
                let workspace = Arc::clone(&workspace);
                let provider = provider.clone();
                let sessions = sessions.clone();
                let executor = executor.clone();
                let trackers = Arc::clone(&trackers);
                Box::pin(async move {
                    let fresh =
                        read_workspace_config(provider.as_deref(), &workspace.config()).await;
                    workspace.update_config(fresh.clone());
                    let session_id = payload.session_id.to_string();
                    let directory = sessions
                        .as_ref()
                        .and_then(|service| service.api.get_cwd(&payload.session_id).ok())
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let raw = session_messages_to_transcript(&payload.messages);
                    if fresh.gate.compact_hard_attempt_enabled
                        && fresh.gate.adaptive_gate_enabled
                        && !raw.is_empty()
                        && let Some(executor) = executor
                    {
                        let guard = trackers.get(&session_id).begin();
                        let memory_dir = workspace.memory_dir_for_directory(&directory);
                        let request = TurnEndRequest {
                            session_id: session_id.clone(),
                            directory,
                            memory_dir,
                            raw_delta: raw,
                            context_pressure_ratio: 0.0_f64,
                            trigger_source: TriggerSource::Compact,
                            now_ms: now_ms(),
                            is_subagent: false,
                            signal: context_management_contracts::CancellationToken::new(),
                        };
                        let task_workspace = Arc::clone(&workspace);
                        let task = tokio::spawn(async move {
                            let _guard = guard;
                            if let Err(error) = task_workspace
                                .run_turn_end(request, executor.as_ref())
                                .await
                            {
                                agent_telemetry::event!(
                                    Warn,
                                    "memory_auto_workspace_compact_extraction_failed",
                                );
                                warn!(
                                    target: "codeagent_memory_auto_workspace",
                                    error_kind = error.kind(),
                                    "memory_auto_workspace_compact_extraction_failed"
                                );
                            }
                        });
                        if fresh.gate.compact_barrier_timeout_ms > 0_i64 {
                            let barrier_ms = u64::try_from(fresh.gate.compact_barrier_timeout_ms)
                                .unwrap_or(u64::MAX);
                            let _ =
                                tokio::time::timeout(Duration::from_millis(barrier_ms), task).await;
                        }
                    }
                    next.run(payload).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_compact_completed_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoWorkspace>,
    sessions: Option<Arc<SessionService>>,
) -> io::Result<()> {
    context
        .on(Listener::<CompactCompletedEvent>::observer(
            move |_, envelope: EventEnvelope<CompactCompletedArgs>| {
                let workspace = Arc::clone(&workspace);
                let sessions = sessions.clone();
                async move {
                    let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                    let remaining_ids: Vec<String> = sessions
                        .as_ref()
                        .and_then(|service| {
                            service.api.get_session_messages(&session_id, None).ok()
                        })
                        .map(|view| {
                            session_messages_to_transcript(&view.messages)
                                .into_iter()
                                .filter(|message| message.role.is_user_or_assistant())
                                .map(|message| message.id)
                                .collect()
                        })
                        .unwrap_or_default();
                    let anchor = remaining_ids.last().cloned();
                    workspace.reconcile_cursor(
                        session_id.as_str(),
                        anchor.as_deref(),
                        &remaining_ids,
                    );
                    let home_text = std::env::home_dir()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if let Ok(Some(_)) = compact_session_notes(&home_text, session_id.as_str()) {
                        agent_telemetry::event!(
                            Debug,
                            "memory_auto_workspace_session_notes_compacted",
                        );
                        debug!(
                            target: "codeagent_memory_auto_workspace",
                            "memory_auto_workspace_session_notes_compacted"
                        );
                    }
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_session_closed_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoWorkspace>,
    trackers: Arc<Trackers>,
    injections: Arc<SessionMemoryInjectionState>,
) -> io::Result<()> {
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                let workspace = Arc::clone(&workspace);
                let trackers = Arc::clone(&trackers);
                let injections = Arc::clone(&injections);
                async move {
                    let tracker = trackers.get(session_id.as_str());
                    tracker.drain(Duration::from_millis(60_000)).await;
                    trackers.remove(session_id.as_str());
                    workspace.reset_session(session_id.as_str());
                    injections.clear(session_id.as_str());
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}
