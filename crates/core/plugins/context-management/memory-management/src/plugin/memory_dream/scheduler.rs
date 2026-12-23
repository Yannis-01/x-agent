//! Periodic background scheduler and shared schedule execution for memory-dream.

use std::{
    collections::BTreeMap, convert::Infallible, future::Future, io, sync::Arc, time::Duration,
};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ListSessionsParams, ParentType, SessionResponse};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::PluginRunContext;
use tokio::time::MissedTickBehavior;
use tracing::{debug, warn};

use super::executor::SubagentDreamExecutor;
use crate::memory_dream::{
    DreamRequest, MemoryDream, derive_memory_dir, lock::default_process_probe, read_dream_config,
    read_last_consolidated_at,
};

/// Dream scheduler period; aligned with the 10-minute session scan throttle.
pub const DREAM_SCHEDULER_INTERVAL_MS: u64 = 600_000_u64;

/// Shared services and state used by both turn-end and periodic dream triggers.
#[derive(Clone)]
pub(super) struct DreamScheduleDeps {
    pub(super) workspace: Arc<MemoryDream>,
    pub(super) provider: Option<Arc<SettingsProvider>>,
    pub(super) sessions: Option<Arc<SessionService>>,
    pub(super) transcripts: Option<Arc<TranscriptService>>,
    pub(super) executor: Option<Arc<SubagentDreamExecutor>>,
}

/// Candidate session considered for periodic dream scheduling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamTargetCandidate {
    pub session_id: String,
    pub directory: String,
    pub memory_dir: String,
    pub updated_at: u64,
    pub is_subagent: bool,
}

/// Selected dream target for one distinct memory directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamTarget {
    pub session_id: String,
    pub directory: String,
    pub memory_dir: String,
}

/// Scheduler period.
pub fn scheduler_interval() -> Duration {
    Duration::from_millis(DREAM_SCHEDULER_INTERVAL_MS)
}

/// Pick the newest valid main session for each distinct memory directory.
///
/// Subagent sessions and entries without a session id or memory directory are
/// ignored. Ties on `updated_at` resolve to the lexicographically larger
/// session id so the result does not depend on input order.
pub fn select_dream_targets<I>(candidates: I) -> Vec<DreamTarget>
where
    I: IntoIterator<Item = DreamTargetCandidate>,
{
    let mut best: BTreeMap<String, DreamTargetCandidate> = BTreeMap::new();
    for candidate in candidates {
        if candidate.is_subagent
            || candidate.session_id.is_empty()
            || candidate.memory_dir.is_empty()
        {
            continue;
        }
        let replace = match best.get(&candidate.memory_dir) {
            Some(existing) => {
                (candidate.updated_at, candidate.session_id.as_str())
                    > (existing.updated_at, existing.session_id.as_str())
            }
            None => true,
        };
        if replace {
            best.insert(candidate.memory_dir.clone(), candidate);
        }
    }
    best.into_iter()
        .map(|(memory_dir, candidate)| DreamTarget {
            session_id: candidate.session_id,
            directory: candidate.directory,
            memory_dir,
        })
        .collect()
}

/// Convert session service responses into dream targets.
pub fn targets_from_sessions(sessions: &[SessionResponse]) -> Vec<DreamTarget> {
    let candidates = sessions.iter().filter_map(|response| {
        let info = &response.info;
        let is_subagent = info.parent_type == Some(ParentType::Parent);
        let directory = info.directory.to_string_lossy().into_owned();
        if is_subagent || directory.is_empty() {
            return None;
        }
        Some(DreamTargetCandidate {
            session_id: info.id.to_string(),
            memory_dir: derive_memory_dir(&directory),
            directory,
            updated_at: info.time.updated.unwrap_or(0_u64),
            is_subagent,
        })
    });
    select_dream_targets(candidates)
}

/// Run the periodic scheduler loop until `stop` resolves.
///
/// The first tick happens after one full interval. If `stop` resolves while a
/// tick is in flight, the tick future is dropped and the loop exits promptly.
pub async fn run_scheduler_loop<F, Fut>(
    interval: Duration,
    stop: impl Future<Output = ()> + Send,
    mut tick: F,
) where
    F: FnMut() -> Fut + Send,
    Fut: Future<Output = ()> + Send,
{
    let start = tokio::time::Instant::now() + interval;
    let mut ticker = tokio::time::interval_at(start, interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut stop = std::pin::pin!(stop);
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            _ = ticker.tick() => {}
        }
        let work = tick();
        tokio::pin!(work);
        tokio::select! {
            biased;
            _ = &mut stop => break,
            _ = &mut work => {}
        }
    }
}

/// Spawn the periodic scheduler owned by the current plugin generation.
pub(super) fn register_scheduler(
    context: &PluginRunContext,
    deps: DreamScheduleDeps,
    non_interactive: bool,
) -> io::Result<()> {
    if non_interactive {
        return Ok(());
    }
    let cancellation = context.cancellation();
    let task = context
        .spawn_task(run_scheduler_loop(
            scheduler_interval(),
            async move { cancellation.cancelled().await },
            move || {
                let deps = deps.clone();
                run_scheduler_tick(deps)
            },
        ))
        .map_err(io::Error::other)?;
    context
        .defer("memory dream scheduler", move || async move {
            let _ = task.join().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
    Ok(())
}

/// Refresh settings, enumerate project targets and schedule each sequentially.
pub(super) async fn run_scheduler_tick(deps: DreamScheduleDeps) {
    let fresh = read_dream_config(deps.provider.as_deref(), &deps.workspace.config()).await;
    deps.workspace.update_config(fresh);
    if !deps.workspace.is_gate_open() {
        agent_telemetry::event!(Debug, "auto_dream.gate.skipped");
        debug!(
            target: "codeagent_memory_dream",
            reason = "disabled",
            "auto_dream.gate.skipped"
        );
        return;
    }
    let Some(sessions) = deps.sessions.as_ref() else {
        return;
    };
    let params = ListSessionsParams {
        roots: Some(true),
        ..ListSessionsParams::default()
    };
    let responses = match sessions.api.list_sessions(params).await {
        Ok(responses) => responses,
        Err(_) => {
            agent_telemetry::event!(Warn, "memory_dream_sessions_list_failed");
            warn!(
                target: "codeagent_memory_dream",
                "memory_dream_sessions_list_failed"
            );
            return;
        }
    };
    for target in targets_from_sessions(&responses) {
        run_schedule(&deps, target.session_id, target.directory).await;
    }
}

/// Shared schedule gate/scan/lock/task flow for one session trigger.
pub(super) async fn run_schedule(deps: &DreamScheduleDeps, session_id: String, directory: String) {
    let fresh = read_dream_config(deps.provider.as_deref(), &deps.workspace.config()).await;
    deps.workspace.update_config(fresh);
    if !deps.workspace.is_gate_open() {
        agent_telemetry::event!(Debug, "auto_dream.gate.skipped", session_id = &session_id);
        debug!(
            target: "codeagent_memory_dream",
            session_id,
            reason = "disabled",
            "auto_dream.gate.skipped"
        );
        return;
    }
    let Some(executor) = deps.executor.as_deref() else {
        agent_telemetry::event!(Warn, "memory_dream_subagent_unavailable");
        warn!(
            target: "codeagent_memory_dream",
            "memory_dream_subagent_unavailable"
        );
        return;
    };
    let memory_dir = derive_memory_dir(&directory);
    let now = now_ms();
    let last = read_last_consolidated_at(&memory_dir);
    let hours_since = if last > 0_i64 {
        (now.saturating_sub(last) as f64) / 3_600_000.0_f64
    } else {
        0.0_f64
    };
    let touched = touched_sessions(&deps.workspace, deps.transcripts.as_ref(), now, last).await;
    let probe = default_process_probe();
    let (decision, prior) = deps
        .workspace
        .prepare_schedule(&memory_dir, now, touched, &probe);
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
        sessions_reviewing: f64::from(touched),
        prompt: String::new(),
    };
    if let Err(error) = deps.workspace.run_dream_task(request, executor).await {
        agent_telemetry::event!(Warn, "memory_dream_task_failed");
        warn!(
            target: "codeagent_memory_dream",
            error_kind = error.kind(),
            "memory_dream_task_failed"
        );
    }
}

async fn touched_sessions(
    workspace: &MemoryDream,
    transcripts: Option<&Arc<TranscriptService>>,
    now: i64,
    last: i64,
) -> u32 {
    if !workspace.session_scan_due(now) {
        return 0_u32;
    }
    let Some(transcripts) = transcripts else {
        return 0_u32;
    };
    let params = ListSessionsParams::default();
    let summaries = match transcripts.api.list_transcripts(&params).await {
        Ok(summaries) => summaries,
        Err(_) => {
            workspace.finish_session_scan(now, false);
            agent_telemetry::event!(Debug, "memory_dream_transcript_scan_failed");
            debug!(
                target: "codeagent_memory_dream",
                "memory_dream_transcript_scan_failed"
            );
            return 0_u32;
        }
    };
    workspace.finish_session_scan(now, true);
    let since = u64::try_from(last.max(0_i64)).unwrap_or(0_u64);
    let count = summaries
        .iter()
        .filter(|summary| summary.updated_at > since)
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}
