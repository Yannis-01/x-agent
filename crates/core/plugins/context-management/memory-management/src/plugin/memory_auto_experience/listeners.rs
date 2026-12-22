//! Event listeners for memory-auto-experience.

use std::{io, sync::Arc, time::Duration};

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::memory::{MemoryTranscriptMessage, MemoryWorkspaceService};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use tracing::warn;

use super::executor::SubagentExperienceExecutor;
use super::transcript::{read_transcript_file, session_or_turn_messages};
use crate::memory_auto_experience::tracker::Trackers;
use crate::memory_auto_experience::{
    ExperienceRunRequest, MemoryAutoExperience, read_auto_experience_config,
};

fn is_subagent_context(hook: &LoopLifecycleHook) -> bool {
    let context = &hook.payload.agent_context;
    context.agent_kind.is_some() || context.parent_agent_id.is_some()
}

/// Register turn-end and session-closed listeners.
#[allow(clippy::too_many_arguments)]
pub(super) fn register_listeners(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoExperience>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    transcripts: Option<Arc<TranscriptService>>,
    memory_workspace: Option<Arc<MemoryWorkspaceService>>,
    executor: Option<Arc<SubagentExperienceExecutor>>,
    trackers: Arc<Trackers>,
) -> io::Result<()> {
    register_turn_end_listener(
        context,
        Arc::clone(&workspace),
        provider,
        sessions.clone(),
        transcripts,
        memory_workspace,
        executor,
        Arc::clone(&trackers),
    )?;
    register_session_closed_listener(context, workspace, trackers)
}

#[allow(clippy::too_many_arguments)]
fn register_turn_end_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoExperience>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    transcripts: Option<Arc<TranscriptService>>,
    memory_workspace: Option<Arc<MemoryWorkspaceService>>,
    executor: Option<Arc<SubagentExperienceExecutor>>,
    trackers: Arc<Trackers>,
) -> io::Result<()> {
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let workspace = Arc::clone(&workspace);
                let provider = provider.clone();
                let sessions = sessions.clone();
                let transcripts = transcripts.clone();
                let memory_workspace = memory_workspace.clone();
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
                        let transcript_messages =
                            collect_transcript(transcripts.as_ref(), &args.session_id).await;
                        let messages = if transcript_messages.is_empty() {
                            session_or_turn_messages(
                                sessions.as_deref(),
                                &session_id,
                                &args.payload.turn.messages,
                            )
                        } else {
                            transcript_messages
                        };
                        spawn_experience_extraction(
                            workspace,
                            provider,
                            memory_workspace,
                            executor,
                            trackers,
                            session_id,
                            directory,
                            messages,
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

async fn collect_transcript(
    transcripts: Option<&Arc<TranscriptService>>,
    session_id: &SessionId,
) -> Vec<MemoryTranscriptMessage> {
    let Some(transcripts) = transcripts else {
        return Vec::new();
    };
    let Ok(Some(path)) = transcripts.api.get_transcript_path(session_id).await else {
        return Vec::new();
    };
    read_transcript_file(&path)
}

#[allow(clippy::too_many_arguments)]
fn spawn_experience_extraction(
    workspace: Arc<MemoryAutoExperience>,
    provider: Option<Arc<SettingsProvider>>,
    memory_workspace: Option<Arc<MemoryWorkspaceService>>,
    executor: Option<Arc<SubagentExperienceExecutor>>,
    trackers: Arc<Trackers>,
    session_id: String,
    directory: String,
    messages: Vec<MemoryTranscriptMessage>,
) {
    let guard = trackers.get(&session_id).begin();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64);
    tokio::spawn(async move {
        let _guard = guard;
        let Some(executor) = executor else {
            agent_telemetry::event!(Warn, "memory_auto_experience_subagent_unavailable");
            warn!(
                target: "codeagent_memory_auto_experience",
                "memory_auto_experience_subagent_unavailable"
            );
            return;
        };
        let fresh = read_auto_experience_config(provider.as_deref(), &workspace.config()).await;
        let memory_dir = crate::memory_auto_experience::paths::resolve_memory_dir(
            memory_workspace.as_deref(),
            &directory,
            fresh.auto_memory_directory.as_deref(),
        );
        workspace.update_config(fresh);
        let request = ExperienceRunRequest {
            session_id,
            directory,
            memory_dir,
            messages,
            now_ms: now,
            is_subagent: false,
            signal: context_management_contracts::CancellationToken::new(),
        };
        if let Err(error) = workspace.run_extraction(request, executor.as_ref()).await {
            agent_telemetry::event!(Warn, "memory_auto_experience_turn_extraction_failed");
            warn!(
                target: "codeagent_memory_auto_experience",
                error_kind = error.kind(),
                "memory_auto_experience_turn_extraction_failed"
            );
        }
    });
}

fn register_session_closed_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryAutoExperience>,
    trackers: Arc<Trackers>,
) -> io::Result<()> {
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope: EventEnvelope<_>| {
                let session_id: SessionId = SessionEventEnvelope::session_id(&envelope);
                let workspace = Arc::clone(&workspace);
                let trackers = Arc::clone(&trackers);
                async move {
                    let tracker = trackers.get(session_id.as_str());
                    tracker.drain(Duration::from_millis(60_000)).await;
                    trackers.remove(session_id.as_str());
                    workspace.reset_session(session_id.as_str());
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}
