//! Cordis adapter for memory-experience.

use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

use agent_runtime_contracts::execution_and_scheduling::InputOrigin;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLifecycleWaterfall, LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    Document, FieldSpec, Registration, SettingsValue,
};
use context_management_contracts::{
    CancellationToken, EventEnvelope, SessionEventEnvelope, SessionId,
    context::context_attachments::{
        AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSerializeService,
    },
    context::service::ContextAttachmentsService,
    context::service::context_attachments::AttachmentCollectEvent,
    memory::{
        MemoryDeleteEvent, MemoryDeletePayload, MemoryExperienceFeedbackAppliedEvent,
        MemoryExperienceFeedbackAppliedPayload, MemoryExperienceInjectCompletedEvent,
        MemoryExperienceInjectCompletedPayload, MemoryExperienceService, MemoryRecallEvent,
        MemoryRecallPayload, MemoryStatsService, MemoryWorkspaceService,
    },
    session::ParentType,
    session::service::{SessionClosedEvent, SessionService},
    session::{AttachmentMessage, Message, MessageBlock, MessageExt, SessionError},
};
use cordis_plugin_sdk::{
    Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use fs_contracts::services::FileSystemService;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use tokio::sync::oneshot;
use tracing::{debug, warn};

use crate::memory_experience::{
    MemoryExperience, MemoryExperienceConfig, MemoryExperienceEventEmitter,
    prefetch::{
        ATTACHMENT_RELEVANT_EXPERIENCES, derive_last_error_signature,
        relevant_experiences_attachment, should_prefetch_experience,
    },
    telemetry::emit_prefetch_collected_telemetry,
};

struct ContextEmitter {
    context: Context,
}

impl MemoryExperienceEventEmitter for ContextEmitter {
    fn emit_recall(&self, payload: MemoryRecallPayload) {
        if self
            .context
            .emit::<MemoryRecallEvent>(crate::event_envelope::envelope_for::<MemoryRecallEvent, _>(
                payload,
            ))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_experience_recall_dispatch_failed");
            debug!("memory_experience_recall_dispatch_failed");
        }
    }
    fn emit_inject_completed(&self, payload: MemoryExperienceInjectCompletedPayload) {
        if self
            .context
            .emit::<MemoryExperienceInjectCompletedEvent>(crate::event_envelope::envelope_for::<
                MemoryExperienceInjectCompletedEvent,
                _,
            >(payload))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_experience_inject_event_dispatch_failed");
            debug!("memory_experience_inject_event_dispatch_failed");
        }
    }
    fn emit_feedback_applied(&self, payload: MemoryExperienceFeedbackAppliedPayload) {
        if self
            .context
            .emit::<MemoryExperienceFeedbackAppliedEvent>(crate::event_envelope::envelope_for::<
                MemoryExperienceFeedbackAppliedEvent,
                _,
            >(payload))
            .is_err()
        {
            agent_telemetry::event!(Debug, "memory_experience_feedback_event_dispatch_failed");
            debug!("memory_experience_feedback_event_dispatch_failed");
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
            agent_telemetry::event!(Debug, "memory_experience_delete_dispatch_failed");
            debug!("memory_experience_delete_dispatch_failed");
        }
    }
}

struct ExperienceAttachmentSerializer;

impl AttachmentSerializeService for ExperienceAttachmentSerializer {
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
                    "experience attachment subtype {:?} has no text content",
                    attachment.subtype
                ))
            })?;
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
    }
}

struct PendingPrefetch {
    receiver: oneshot::Receiver<Vec<AttachmentMessage>>,
    cancel: CancellationToken,
    started_at: Instant,
}

struct PrefetchRequest {
    session_id: SessionId,
    memory_dir: String,
    query: String,
    messages: Vec<Message>,
    query_source: String,
    parent_cancellation: CancellationToken,
}

#[derive(Default)]
struct PrefetchState {
    pending: Mutex<HashMap<SessionId, PendingPrefetch>>,
    memory_dirs: Mutex<HashMap<SessionId, String>>,
    prompts: Mutex<HashMap<SessionId, RecordedPrompt>>,
    query_sources: Mutex<HashMap<SessionId, String>>,
}

struct RecordedPrompt {
    text: String,
    started: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn start_prefetch(
    experience: Arc<MemoryExperience>,
    state: Arc<PrefetchState>,
    request: PrefetchRequest,
) -> bool {
    let PrefetchRequest {
        session_id,
        memory_dir,
        query,
        messages,
        query_source,
        parent_cancellation,
    } = request;
    let config = experience.config();
    if !should_prefetch_experience(
        &query_source,
        &query,
        config.auto_memory_enabled,
        config.experience_enabled,
    ) {
        return false;
    }
    let error_signature = derive_last_error_signature(&messages);
    lock(&state.memory_dirs).insert(session_id.clone(), memory_dir.clone());
    let child = CancellationToken::new();
    let state_cancel = child.clone();
    let (sender, receiver) = oneshot::channel();
    {
        let mut pending = lock(&state.pending);
        if let Some(previous) = pending.insert(
            session_id,
            PendingPrefetch {
                receiver,
                cancel: state_cancel,
                started_at: Instant::now(),
            },
        ) {
            previous.cancel.cancel();
        }
    }
    tokio::spawn(async move {
        let retrieve_experience = Arc::clone(&experience);
        let retrieve_dir = memory_dir.clone();
        let retrieve_query = query.clone();
        let retrieve_task = retrieve_experience.retrieve_experiences_async(
            &retrieve_query,
            &retrieve_dir,
            Some(
                context_management_contracts::memory::ExperienceRetrieveOptions { error_signature },
            ),
            child.clone(),
        );
        tokio::pin!(retrieve_task);
        let result = tokio::select! {
            biased;
            _ = parent_cancellation.cancelled() => {
                child.cancel();
                return;
            }
            result = &mut retrieve_task => result,
        };
        if child.is_cancelled() {
            return;
        }
        let attachments = match result {
            Ok(result) => {
                if result.experiences.is_empty() {
                    Vec::new()
                } else {
                    let paths: Vec<String> = result
                        .experiences
                        .iter()
                        .map(|ranked| ranked.experience.filename.clone())
                        .collect();
                    let _ = retrieve_experience.set_last_experience_hit_paths(paths);
                    let _ = retrieve_experience.inject_experiences(&result, &retrieve_dir);
                    let v2 = retrieve_experience.is_memory_recall_v2_enabled();
                    relevant_experiences_attachment(&result, v2)
                        .into_iter()
                        .collect()
                }
            }
            Err(error) => {
                agent_telemetry::event!(Warn, "memory_experience_prefetch_failed");
                warn!(error = %error.kind(), "memory_experience_prefetch_failed");
                Vec::new()
            }
        };
        let _ = sender.send(attachments);
    });
    true
}

fn take_ready_attachments(state: &PrefetchState, session_id: &SessionId) -> Vec<AttachmentMessage> {
    let ready = {
        let mut pending = lock(&state.pending);
        let Some(entry) = pending.get_mut(session_id) else {
            return Vec::new();
        };
        let started_at = entry.started_at;
        match entry.receiver.try_recv() {
            Ok(attachments) => {
                pending.remove(session_id);
                Some((attachments, started_at))
            }
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => {
                pending.remove(session_id);
                None
            }
        }
    };
    let Some((attachments, started_at)) = ready else {
        return Vec::new();
    };
    let duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    emit_prefetch_collected_telemetry(session_id.as_str(), attachments.len(), duration_ms);
    attachments
}

fn reset_session(state: &PrefetchState, session_id: &SessionId) {
    cancel_pending(state, session_id);
    lock(&state.prompts).remove(session_id);
    lock(&state.query_sources).remove(session_id);
}

fn cancel_pending(state: &PrefetchState, session_id: &SessionId) {
    if let Some(pending) = lock(&state.pending).remove(session_id) {
        pending.cancel.cancel();
    }
    lock(&state.memory_dirs).remove(session_id);
}

fn resolve_memory_dir_for(
    workspace: Option<&MemoryWorkspaceService>,
    directory: &str,
    auto_memory_directory: Option<&str>,
) -> String {
    workspace
        .and_then(|service| service.resolve_memory_dir(directory).ok())
        .unwrap_or_else(|| default_memory_dir(directory, auto_memory_directory))
}

#[allow(clippy::too_many_arguments)]
fn start_for_directory(
    experience: &Arc<MemoryExperience>,
    state: &Arc<PrefetchState>,
    workspace: Option<&MemoryWorkspaceService>,
    auto_memory_directory: Option<&str>,
    session_id: &SessionId,
    directory: &str,
    query: &str,
    messages: &[Message],
    query_source: &str,
    parent_cancellation: CancellationToken,
) -> bool {
    if !experience.config().auto_memory_enabled {
        return false;
    }
    let memory_dir = resolve_memory_dir_for(workspace, directory, auto_memory_directory);
    start_prefetch(
        Arc::clone(experience),
        Arc::clone(state),
        PrefetchRequest {
            session_id: session_id.clone(),
            memory_dir,
            query: query.to_owned(),
            messages: messages.to_vec(),
            query_source: query_source.to_owned(),
            parent_cancellation,
        },
    )
}

async fn resolve_query_source(
    state: &PrefetchState,
    sessions: Option<&SessionService>,
    session_id: &SessionId,
) -> String {
    if let Some(cached) = lock(&state.query_sources).get(session_id).cloned() {
        return cached;
    }
    let Some(sessions) = sessions else {
        return "main".to_owned();
    };
    match sessions.api.get_session(session_id).await {
        Ok(response) => {
            let source = if response.info.parent_type == Some(ParentType::Parent) {
                "subagent"
            } else {
                "main"
            };
            lock(&state.query_sources).insert(session_id.clone(), source.to_owned());
            source.to_owned()
        }
        Err(_) => "main".to_owned(),
    }
}

async fn try_prompt_prefetch(
    experience: &Arc<MemoryExperience>,
    state: &Arc<PrefetchState>,
    sessions: Option<&SessionService>,
    workspace: Option<&MemoryWorkspaceService>,
    auto_memory_directory: Option<&str>,
    session_id: &SessionId,
    prompt_text: &str,
) -> bool {
    let Some(sessions) = sessions else {
        return false;
    };
    let Ok(directory) = sessions.api.get_cwd(session_id) else {
        return false;
    };
    let directory_text = directory.to_string_lossy().into_owned();
    let messages = sessions
        .api
        .get_session_messages(session_id, None)
        .map(|view| view.messages)
        .unwrap_or_default();
    let query_source = resolve_query_source(state, Some(sessions), session_id).await;
    start_for_directory(
        experience,
        state,
        workspace,
        auto_memory_directory,
        session_id,
        &directory_text,
        prompt_text,
        &messages,
        &query_source,
        CancellationToken::new(),
    )
}

fn last_user_text(messages: &[core_contracts::KernelMessage]) -> Option<String> {
    messages.iter().rev().find_map(|message| match message {
        core_contracts::KernelMessage::User(text) if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    })
}

fn last_session_user_text(messages: &[Message]) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        if !matches!(message, Message::User(_)) {
            return None;
        }
        let text = message
            .blocks()
            .iter()
            .filter_map(|block| match block {
                MessageBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        (!text.trim().is_empty()).then_some(text)
    })
}

#[allow(clippy::too_many_arguments)]
fn process_user_prompt(
    experience: &Arc<MemoryExperience>,
    state: &Arc<PrefetchState>,
    workspace: Option<&MemoryWorkspaceService>,
    auto_memory_directory: Option<&str>,
    session_id: &SessionId,
    directory: Option<&Path>,
    payload_prompt: &str,
    query_source: &str,
    messages: &[Message],
    cancellation: &CancellationToken,
) {
    let recorded = lock(&state.prompts).remove(session_id);
    let effective_prompt = if payload_prompt.trim().is_empty() {
        recorded
            .as_ref()
            .map(|entry| entry.text.clone())
            .unwrap_or_default()
    } else {
        payload_prompt.to_owned()
    };
    if effective_prompt.trim().is_empty() {
        return;
    }
    let recorded_started = recorded.as_ref().is_some_and(|entry| entry.started);
    let allowed = should_prefetch_experience(
        query_source,
        &effective_prompt,
        experience.config().auto_memory_enabled,
        experience.config().experience_enabled,
    );
    if recorded_started && !allowed {
        cancel_pending(state, session_id);
        return;
    }
    if recorded_started || !allowed {
        return;
    }
    let Some(directory) = directory else {
        return;
    };
    let directory_text = directory.to_string_lossy();
    start_for_directory(
        experience,
        state,
        workspace,
        auto_memory_directory,
        session_id,
        &directory_text,
        &effective_prompt,
        messages,
        query_source,
        cancellation.clone(),
    );
}

fn register_listeners(
    context: &PluginRunContext,
    experience: Arc<MemoryExperience>,
    session_opt: Option<Arc<SessionService>>,
    workspace_opt: Option<Arc<MemoryWorkspaceService>>,
    auto_memory_directory: Option<String>,
) -> io::Result<()> {
    let state = Arc::new(PrefetchState::default());
    register_prompt_listener(
        context,
        &experience,
        &state,
        session_opt.clone(),
        workspace_opt.clone(),
        auto_memory_directory.clone(),
    )?;
    register_attachment_collect_listener(
        context,
        &experience,
        &state,
        session_opt.clone(),
        workspace_opt,
        auto_memory_directory,
    )?;
    register_feedback_listener(context, &experience, &state, session_opt)?;
    register_session_closed_listener(context, &state)?;
    Ok(())
}

fn register_prompt_listener(
    context: &PluginRunContext,
    experience: &Arc<MemoryExperience>,
    state: &Arc<PrefetchState>,
    sessions: Option<Arc<SessionService>>,
    workspace: Option<Arc<MemoryWorkspaceService>>,
    auto_memory_directory: Option<String>,
) -> io::Result<()> {
    let prompt_experience = Arc::clone(experience);
    let prompt_state = Arc::clone(state);
    let prompt_sessions = sessions;
    let prompt_workspace = workspace;
    let prompt_auto_dir = auto_memory_directory;
    context
        .on(
            Listener::<LoopPromptWaterfall>::around(move |_, args: LoopPromptArgs, next| {
                let experience = Arc::clone(&prompt_experience);
                let state = Arc::clone(&prompt_state);
                let sessions = prompt_sessions.clone();
                let workspace = prompt_workspace.clone();
                let auto_dir = prompt_auto_dir.clone();
                Box::pin(async move {
                    let session_id = args.session_id.clone();
                    let user_origin = matches!(args.origin, InputOrigin::User);
                    lock(&state.prompts).remove(&session_id);
                    let output = next.run(args).await;
                    if user_origin
                        && let Ok(LoopPromptOutput::Continue { prompt }) = &output
                        && !prompt.text.trim().is_empty()
                    {
                        let started = try_prompt_prefetch(
                            &experience,
                            &state,
                            sessions.as_deref(),
                            workspace.as_deref(),
                            auto_dir.as_deref(),
                            &session_id,
                            &prompt.text,
                        )
                        .await;
                        lock(&state.prompts).insert(
                            session_id,
                            RecordedPrompt {
                                text: prompt.text.clone(),
                                started,
                            },
                        );
                    }
                    output
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_attachment_collect_listener(
    context: &PluginRunContext,
    experience: &Arc<MemoryExperience>,
    state: &Arc<PrefetchState>,
    sessions: Option<Arc<SessionService>>,
    workspace: Option<Arc<MemoryWorkspaceService>>,
    auto_memory_directory: Option<String>,
) -> io::Result<()> {
    let collect_experience = Arc::clone(experience);
    let collect_state = Arc::clone(state);
    context
        .on(Listener::<AttachmentCollectEvent>::mapper(
            move |_, mut payload: AttachmentCollectPayload| {
                let experience = Arc::clone(&collect_experience);
                let state = Arc::clone(&collect_state);
                let sessions = sessions.clone();
                let workspace = workspace.clone();
                let auto_dir = auto_memory_directory.clone();
                async move {
                    let session_id = payload.session_id.clone();
                    match &payload.phase {
                        AttachmentCollectPhase::UserPromptSubmit { prompt } => {
                            let directory = sessions
                                .as_ref()
                                .and_then(|service| service.api.get_cwd(&session_id).ok());
                            process_user_prompt(
                                &experience,
                                &state,
                                workspace.as_deref(),
                                auto_dir.as_deref(),
                                &session_id,
                                directory.as_deref(),
                                &prompt.text,
                                &payload.query_source.0,
                                &payload.messages,
                                &payload.cancellation,
                            );
                            payload
                                .attachments
                                .extend(take_ready_attachments(&state, &session_id));
                        }
                        AttachmentCollectPhase::TurnStart { .. }
                        | AttachmentCollectPhase::TurnEnd { .. } => {
                            payload
                                .attachments
                                .extend(take_ready_attachments(&state, &session_id));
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

fn register_feedback_listener(
    context: &PluginRunContext,
    experience: &Arc<MemoryExperience>,
    state: &Arc<PrefetchState>,
    sessions: Option<Arc<SessionService>>,
) -> io::Result<()> {
    let feedback_experience = Arc::clone(experience);
    let feedback_state = Arc::clone(state);
    let feedback_sessions = sessions;
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let experience = Arc::clone(&feedback_experience);
                let state = Arc::clone(&feedback_state);
                let sessions = feedback_sessions.clone();
                Box::pin(async move {
                    let last_user = if matches!(args.stage, LoopLifecycleStage::AfterTurnEnd) {
                        sessions
                            .as_ref()
                            .and_then(|sessions| {
                                sessions
                                    .api
                                    .get_session_messages(&args.session_id, None)
                                    .ok()
                            })
                            .and_then(|view| last_session_user_text(&view.messages))
                            .or_else(|| last_user_text(&args.payload.turn.messages))
                    } else {
                        None
                    };
                    if let Some(user_text) = last_user
                        && let Some(feedback_result) = experience.detect_feedback(&user_text)
                    {
                        let hit_paths = experience
                            .get_last_experience_hit_paths()
                            .unwrap_or_default();
                        let memory_dir = lock(&state.memory_dirs).get(&args.session_id).cloned();
                        if !hit_paths.is_empty()
                            && let Some(memory_dir) = memory_dir
                        {
                            if let Err(error) =
                                experience.apply_feedback(&memory_dir, hit_paths, feedback_result)
                            {
                                agent_telemetry::event!(Warn, "memory_experience_feedback_failed");
                                warn!(error = %error.kind(), "memory_experience_feedback_failed");
                            }
                            let _ = experience.set_last_experience_hit_paths(Vec::new());
                        }
                    }
                    next.run(args).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_session_closed_listener(
    context: &PluginRunContext,
    state: &Arc<PrefetchState>,
) -> io::Result<()> {
    let closed_state = Arc::clone(state);
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                reset_session(&closed_state, &session_id);
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn default_memory_dir(directory: &str, auto_memory_directory: Option<&str>) -> String {
    if let Some(override_dir) =
        crate::memory_experience::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
    {
        return override_dir;
    }
    let home = std::env::home_dir().unwrap_or_default();
    if let Some(settings_dir) = auto_memory_directory
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return crate::memory_workspace::expand_tilde(settings_dir, &home)
            .to_string_lossy()
            .into_owned();
    }
    let base = crate::memory_experience::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".cac"));
    let root = crate::memory_workspace::canonical_git_root(Path::new(directory));
    base.join("projects")
        .join(crate::memory_workspace::sanitize_path(&root))
        .join("memory")
        .to_string_lossy()
        .into_owned()
}

fn resolve_experience_config(
    base: &MemoryExperienceConfig,
    settings: Option<&Document>,
    env_auto_memory_disabled: bool,
) -> (MemoryExperienceConfig, Option<String>) {
    let mut resolved = base.clone();
    let mut auto_memory_directory = None;
    if let Some(values) = settings {
        if let Some(value) = values
            .get("experienceEnabled")
            .and_then(SettingsValue::as_bool)
        {
            resolved.experience_enabled = value;
        }
        if let Some(value) = values
            .get("autoMemoryEnabled")
            .and_then(SettingsValue::as_bool)
        {
            resolved.auto_memory_enabled = value;
        }
        if let Some(value) = values
            .get("autoMemoryDirectory")
            .and_then(SettingsValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            auto_memory_directory = Some(value.to_owned());
        }
    }
    if env_auto_memory_disabled {
        resolved.auto_memory_enabled = false;
    }
    (resolved, auto_memory_directory)
}

fn is_auto_memory_disabled_by_env() -> bool {
    crate::memory_experience::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
        || crate::memory_experience::env_access::is_truthy("CODEAGENT3_SIMPLE")
        || (crate::memory_experience::env_access::is_truthy("CODEAGENT3_REMOTE")
            && crate::memory_experience::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none())
}

fn register_attachment_serializer(context: &PluginRunContext) {
    let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() else {
        return;
    };
    if attachments
        .api
        .register_attachment_serialize_service(
            ATTACHMENT_RELEVANT_EXPERIENCES,
            Box::new(ExperienceAttachmentSerializer),
        )
        .is_err()
    {
        agent_telemetry::event!(Warn, "memory_experience_serializer_register_failed");
        warn!(
            attachment_subtype = ATTACHMENT_RELEVANT_EXPERIENCES,
            "memory_experience_serializer_register_failed"
        );
    }
}

/// Cordis component publishing experience memory.
pub struct MemoryExperiencePlugin;

impl Plugin for MemoryExperiencePlugin {
    type Config = MemoryExperienceConfig;
    type Input = MemoryExperienceConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryExperienceService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<MemoryStatsService>()
            .optional::<ContextAttachmentsService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SessionService>()
            .optional::<MemoryWorkspaceService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
            let registration = Registration::new(
                "memory_experience",
                [FieldSpec::boolean("experienceEnabled")],
            );
            if let Err(error) = registry.register_fields(registration) {
                agent_telemetry::event!(Warn, "memory_experience_settings_registration_failed");
                warn!(error = %error, "memory_experience_settings_registration_failed");
            }
        }
        let settings_document =
            if let Some(provider) = context.service_snapshot::<SettingsProvider>().ok() {
                provider
                    .read_user()
                    .await
                    .ok()
                    .and_then(|layer| layer.values)
            } else {
                None
            };
        let (resolved, auto_memory_directory) = resolve_experience_config(
            config,
            settings_document.as_ref(),
            is_auto_memory_disabled_by_env(),
        );
        let stats = context.service_snapshot::<MemoryStatsService>().ok();
        let mut experience =
            MemoryExperience::new(resolved).with_event_emitter(Arc::new(ContextEmitter {
                context: context.context().clone(),
            }));
        if let Some(stats) = stats {
            experience = experience.with_stats_service(stats);
        }
        let experience = Arc::new(experience);
        let sessions = context.service_snapshot::<SessionService>().ok();
        let workspace = context.service_snapshot::<MemoryWorkspaceService>().ok();
        register_listeners(
            &context,
            Arc::clone(&experience),
            sessions,
            workspace,
            auto_memory_directory,
        )?;
        register_attachment_serializer(&context);
        context
            .provide(Arc::new(MemoryExperienceService::new(Box::new(
                (*experience).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/memory_experience/plugin/tests.rs"]
mod tests;
