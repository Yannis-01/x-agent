//! Cordis adapter for memory-experience.

use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    time::Instant,
};

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration, SettingsValue};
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
    session::service::{SessionClosedEvent, SessionService},
    session::{AttachmentMessage, Message, SessionError},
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
    if let Some(pending) = lock(&state.pending).remove(session_id) {
        pending.cancel.cancel();
    }
    lock(&state.memory_dirs).remove(session_id);
}

fn last_user_text(messages: &[core_contracts::KernelMessage]) -> Option<String> {
    messages.iter().rev().find_map(|message| match message {
        core_contracts::KernelMessage::User(text) if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    })
}

fn register_listeners(
    context: &PluginRunContext,
    experience: Arc<MemoryExperience>,
    session_opt: Option<Arc<SessionService>>,
    workspace_opt: Option<Arc<MemoryWorkspaceService>>,
) -> io::Result<()> {
    let state = Arc::new(PrefetchState::default());
    let collect_experience = Arc::clone(&experience);
    let collect_sessions = session_opt;
    let collect_workspace = workspace_opt;
    let collect_state = Arc::clone(&state);
    context
        .on(Listener::<AttachmentCollectEvent>::mapper(
            move |_, mut payload: AttachmentCollectPayload| {
                let experience = Arc::clone(&collect_experience);
                let sessions = collect_sessions.clone();
                let workspace = collect_workspace.clone();
                let state = Arc::clone(&collect_state);
                async move {
                    let session_id = payload.session_id.clone();
                    match &payload.phase {
                        AttachmentCollectPhase::UserPromptSubmit { prompt } => {
                            if !prompt.text.trim().is_empty() {
                                let directory = sessions
                                    .as_ref()
                                    .and_then(|sessions| sessions.api.get_cwd(&session_id).ok());
                                if let Some(directory) = directory {
                                    let directory_text = directory.to_string_lossy().into_owned();
                                    if experience.config().auto_memory_enabled {
                                        let memory_dir = workspace
                                            .as_ref()
                                            .and_then(|service| {
                                                service.resolve_memory_dir(&directory_text).ok()
                                            })
                                            .unwrap_or_else(|| default_memory_dir(&directory_text));
                                        start_prefetch(
                                            Arc::clone(&experience),
                                            Arc::clone(&state),
                                            PrefetchRequest {
                                                session_id: session_id.clone(),
                                                memory_dir,
                                                query: prompt.text.clone(),
                                                messages: payload.messages.clone(),
                                                query_source: payload.query_source.0.clone(),
                                                parent_cancellation: payload.cancellation.clone(),
                                            },
                                        );
                                    }
                                }
                            }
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

    let feedback_experience = Arc::clone(&experience);
    let feedback_state = Arc::clone(&state);
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let experience = Arc::clone(&feedback_experience);
                let state = Arc::clone(&feedback_state);
                Box::pin(async move {
                    if matches!(args.stage, LoopLifecycleStage::AfterTurnEnd)
                        && let Some(user_text) = last_user_text(&args.payload.turn.messages)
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

    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                reset_session(&state, &session_id);
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

fn default_memory_dir(directory: &str) -> String {
    if let Some(override_dir) =
        crate::memory_experience::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
    {
        return override_dir;
    }
    let home = std::env::home_dir().unwrap_or_default();
    let base = crate::memory_experience::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".cac"));
    let root = canonical_git_root_for(directory);
    base.join("projects")
        .join(sanitize_project(&root))
        .join("memory")
        .to_string_lossy()
        .into_owned()
}

fn canonical_git_root_for(directory: &str) -> std::path::PathBuf {
    let start = std::path::PathBuf::from(directory);
    for ancestor in start.ancestors() {
        if ancestor.join(".git").exists() {
            return ancestor.to_path_buf();
        }
    }
    start
}

fn sanitize_project(path: &std::path::Path) -> String {
    let mut sanitized: String = path
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        sanitized.push('-');
    }
    sanitized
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
                warn!(error = %error, "memory_experience_settings_registration_failed");
            }
        }
        let mut resolved = config.clone();
        if crate::memory_experience::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
            || crate::memory_experience::env_access::is_truthy("CODEAGENT3_SIMPLE")
            || (crate::memory_experience::env_access::is_truthy("CODEAGENT3_REMOTE")
                && crate::memory_experience::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
                    .is_none())
        {
            resolved.auto_memory_enabled = false;
        }
        let settings_provider = context.service_snapshot::<SettingsProvider>().ok();
        if let Some(provider) = settings_provider.as_ref()
            && let Ok(layer) = provider.read_user().await
            && let Some(values) = layer.values.as_ref()
        {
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
        }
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
        register_listeners(&context, Arc::clone(&experience), sessions, workspace)?;
        register_attachment_serializer(&context);
        context
            .provide(Arc::new(MemoryExperienceService::new(Box::new(
                (*experience).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
