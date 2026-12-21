//! Event listeners for memory-dream.

use std::{io, sync::Arc};

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use tracing::{debug, warn};

use super::executor::SubagentDreamExecutor;
use crate::memory_dream::{
    DreamRequest, MemoryDream, derive_memory_dir, lock::default_process_probe, read_dream_config,
};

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

/// Register the turn-end dream scheduling listener.
pub(super) fn register_turn_listener(
    context: &PluginRunContext,
    workspace: Arc<MemoryDream>,
    provider: Option<Arc<SettingsProvider>>,
    sessions: Option<Arc<SessionService>>,
    transcripts: Option<Arc<TranscriptService>>,
    executor: Option<Arc<SubagentDreamExecutor>>,
    non_interactive: bool,
) -> io::Result<()> {
    if non_interactive {
        return Ok(());
    }
    context
        .on(
            Listener::<LoopLifecycleWaterfall>::around(move |_, args: LoopLifecycleHook, next| {
                let workspace = Arc::clone(&workspace);
                let provider = provider.clone();
                let sessions = sessions.clone();
                let transcripts = transcripts.clone();
                let executor = executor.clone();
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
                        spawn_schedule(
                            workspace,
                            provider,
                            transcripts,
                            executor,
                            session_id,
                            directory,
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

fn spawn_schedule(
    workspace: Arc<MemoryDream>,
    provider: Option<Arc<SettingsProvider>>,
    transcripts: Option<Arc<TranscriptService>>,
    executor: Option<Arc<SubagentDreamExecutor>>,
    session_id: String,
    directory: String,
) {
    tokio::spawn(async move {
        let fresh = read_dream_config(provider.as_deref(), &workspace.config()).await;
        workspace.update_config(fresh);
        if !workspace.is_gate_open() {
            debug!(
                target: "codeagent_memory_dream",
                session_id,
                reason = "disabled",
                "auto_dream.gate.skipped"
            );
            return;
        }
        let Some(executor) = executor else {
            warn!(
                target: "codeagent_memory_dream",
                "memory_dream_subagent_unavailable"
            );
            return;
        };
        let memory_dir = derive_memory_dir(&directory);
        let now = now_ms();
        let last = crate::memory_dream::read_last_consolidated_at(&memory_dir);
        let hours_since = if last > 0_i64 {
            (now.saturating_sub(last) as f64) / 3_600_000.0_f64
        } else {
            0.0_f64
        };
        let touched = if workspace.try_session_scan(now) {
            let since = u64::try_from(last.max(0_i64)).unwrap_or(0_u64);
            match transcripts.as_ref() {
                Some(transcripts) => transcripts
                    .api
                    .list_transcripts(None)
                    .await
                    .map(|summaries| {
                        summaries
                            .iter()
                            .filter(|summary| summary.updated_at > since)
                            .count() as u32
                    })
                    .unwrap_or(0_u32),
                None => 0_u32,
            }
        } else {
            0_u32
        };
        let probe = default_process_probe();
        let (decision, prior) = workspace.prepare_schedule(&memory_dir, now, touched, &probe);
        if !decision.allowed {
            return;
        }
        let request = DreamRequest {
            memory_dir,
            session_id,
            now_ms: now,
            operation_id: uuid::Uuid::new_v4().to_string(),
            prior_mtime_ms: prior.unwrap_or(0_i64),
            hours_since,
            sessions_reviewing: touched as f64,
            prompt: String::new(),
        };
        let outcome = workspace.run_dream_task(request, executor.as_ref()).await;
        if let Err(error) = outcome {
            warn!(
                target: "codeagent_memory_dream",
                error_kind = error.kind(),
                "memory_dream_task_failed"
            );
        }
    });
}
