//! Dream coordinator, task execution and service ports.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, RwLock},
    time::Instant,
};

use context_management_contracts::BoxFuture;
use context_management_contracts::memory::{
    DreamActivity, DreamGateDecision, DreamGateReason, DreamScheduleConfig, DreamTaskStatus,
    DreamTurn, ExperienceIndex, MemoryError, MemoryStats, MemoryStatsService,
};
use core_wire::events::dream::{
    EventDreamAbortedProperties, EventDreamCompletedProperties, EventDreamFailedProperties,
    EventDreamProgressProperties, EventDreamStartedProperties,
};
use tracing::{debug, info, warn};

use crate::memory_dream::{
    DreamConfig, activity,
    events::format_rfc3339_ms,
    gate::{schedule_decision as gate_schedule_decision, should_scan_sessions},
    index::{
        diff_changed_files, memory_type_of_file, read_index_file, rebuild_experience_index_files,
        snapshot_memory_files, validate_memory_index,
    },
    lock::{
        default_process_probe, rollback_consolidation_lock, schedule_last_consolidated_at,
        try_acquire_consolidation_lock,
    },
    prompt::{build_consolidation_prompt, format_date_utc, redact_error},
    tasks::DreamTaskRegistry,
};

fn lock_generic<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Dream event notification port (SSE + memory-management/memory.write + telemetry).
pub trait DreamEventEmitter: Send + Sync {
    /// Emit `memory-management/memory.write`.
    fn emit_write(&self, memory_dir: &str, filename: &str, memory_type: &str);
    /// Emit `dream.started`.
    fn emit_started(&self, properties: EventDreamStartedProperties);
    /// Emit `dream.progress`.
    fn emit_progress(&self, properties: EventDreamProgressProperties);
    /// Emit `dream.completed`.
    fn emit_completed(&self, properties: EventDreamCompletedProperties);
    /// Emit `dream.failed`.
    fn emit_failed(&self, properties: EventDreamFailedProperties);
    /// Emit `dream.aborted`.
    fn emit_aborted(&self, properties: EventDreamAbortedProperties);
}

/// No-op dream event emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopDreamEventEmitter;

impl DreamEventEmitter for NoopDreamEventEmitter {
    fn emit_write(&self, _: &str, _: &str, _: &str) {}
    fn emit_started(&self, _: EventDreamStartedProperties) {}
    fn emit_progress(&self, _: EventDreamProgressProperties) {}
    fn emit_completed(&self, _: EventDreamCompletedProperties) {}
    fn emit_failed(&self, _: EventDreamFailedProperties) {}
    fn emit_aborted(&self, _: EventDreamAbortedProperties) {}
}

/// Dream fork execution outcome.
#[derive(Debug, Clone, Default)]
pub struct DreamExecutionOutcome {
    /// Summary text.
    pub summary: Option<String>,
    /// Turn summaries for progress events.
    pub turns: Vec<DreamTurn>,
    /// Total tool use count.
    pub tool_use_count: u32,
    /// Files touched by the fork.
    pub files_touched: Vec<String>,
}

/// Dream execution request.
#[derive(Debug, Clone)]
pub struct DreamRequest {
    /// Memory directory.
    pub memory_dir: String,
    /// Requesting session id.
    pub session_id: String,
    /// Clock value in Unix milliseconds.
    pub now_ms: i64,
    /// Operation id (UUID).
    pub operation_id: String,
    /// Prior lock mtime for rollback.
    pub prior_mtime_ms: i64,
    /// Hours since last consolidation.
    pub hours_since: f64,
    /// Number of sessions reviewing.
    pub sessions_reviewing: f64,
    /// Consolidation prompt.
    pub prompt: String,
}

fn emit_aborted_event(events: &Arc<dyn DreamEventEmitter>, session_id: &str, operation_id: &str) {
    events.emit_aborted(EventDreamAbortedProperties {
        session_id: session_id.to_owned(),
        operation_id: operation_id.to_owned(),
        error: Some("user aborted".into()),
    });
    agent_telemetry::event!(Warn, "auto_dream.aborted", session_id = session_id);
    tracing::warn!(
        target: "codeagent_memory_dream",
        session_id,
        operation_id,
        error = "user aborted",
        "auto_dream.aborted"
    );
}

/// Roll back the lock and emit aborted telemetry when a running task future is
/// cancelled or dropped before reaching a terminal state.
struct DreamTaskGuard {
    memory_dir: String,
    session_id: String,
    operation_id: String,
    prior_mtime_ms: i64,
    events: Arc<dyn DreamEventEmitter>,
    tasks: Arc<DreamTaskRegistry>,
    armed: bool,
}

impl DreamTaskGuard {
    fn new(
        memory_dir: &str,
        session_id: &str,
        operation_id: &str,
        prior_mtime_ms: i64,
        events: &Arc<dyn DreamEventEmitter>,
        tasks: &Arc<DreamTaskRegistry>,
    ) -> Self {
        Self {
            memory_dir: memory_dir.to_owned(),
            session_id: session_id.to_owned(),
            operation_id: operation_id.to_owned(),
            prior_mtime_ms,
            events: Arc::clone(events),
            tasks: Arc::clone(tasks),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DreamTaskGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        rollback_consolidation_lock(&self.memory_dir, self.prior_mtime_ms);
        let _ = self
            .tasks
            .finish(&self.operation_id, DreamTaskStatus::Killed);
        emit_aborted_event(&self.events, &self.session_id, &self.operation_id);
    }
}

/// Dream consolidation executor port.
pub trait DreamExecutor: Send + Sync {
    /// Run one consolidation fork.
    fn consolidate<'a>(
        &'a self,
        request: DreamRequest,
    ) -> BoxFuture<'a, Result<DreamExecutionOutcome, MemoryError>>;
}

/// No-op dream executor.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopDreamExecutor;

impl DreamExecutor for NoopDreamExecutor {
    fn consolidate<'a>(
        &'a self,
        _: DreamRequest,
    ) -> BoxFuture<'a, Result<DreamExecutionOutcome, MemoryError>> {
        Box::pin(async { Ok(DreamExecutionOutcome::default()) })
    }
}

/// Dream execution summary.
#[derive(Debug, Clone)]
pub struct DreamRunSummary {
    /// Generated report text.
    pub report: String,
    /// Collected activity data.
    pub activity: DreamActivity,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Number of changed files.
    pub files_touched_count: u32,
    /// Tool use count.
    pub tool_use_count: u32,
    /// Written files.
    pub written_files: Vec<String>,
}

/// Memory dream service implementation.
#[derive(Clone)]
pub struct MemoryDream {
    config: Arc<RwLock<DreamConfig>>,
    stats: Option<Arc<MemoryStatsService>>,
    events: Arc<dyn DreamEventEmitter>,
    tasks: Arc<DreamTaskRegistry>,
    last_session_scan: Arc<Mutex<i64>>,
}

impl MemoryDream {
    /// Create with configuration.
    pub fn new(config: DreamConfig) -> Self {
        let tasks = Arc::new(DreamTaskRegistry::new(config.max_task_turns));
        Self {
            config: Arc::new(RwLock::new(config)),
            stats: None,
            events: Arc::new(NoopDreamEventEmitter),
            tasks,
            last_session_scan: Arc::new(Mutex::new(0_i64)),
        }
    }

    /// Attach statistics service.
    pub fn with_stats_service(mut self, stats: Arc<MemoryStatsService>) -> Self {
        self.stats = Some(stats);
        self
    }

    /// Attach event emitter.
    pub fn with_event_emitter(mut self, events: Arc<dyn DreamEventEmitter>) -> Self {
        self.events = events;
        self
    }

    /// Current configuration.
    pub fn config(&self) -> DreamConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Update configuration.
    pub fn update_config(&self, config: DreamConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Whether the total gate is open (`!remote && isAutoMemoryEnabled && autoDreamEnabled`).
    pub fn is_gate_open(&self) -> bool {
        let config = self.config();
        !config.remote && config.auto_memory_enabled && config.auto_dream_enabled
    }

    pub(crate) fn stats_map(&self, memory_dir: &str) -> MemoryStats {
        self.stats
            .as_ref()
            .and_then(|stats| stats.read_memory_stats(memory_dir).ok())
            .unwrap_or_default()
    }

    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            .unwrap_or(0_i64)
    }

    /// Whether the throttled session touch scan may start now.
    ///
    /// Checking does not advance the throttle; call [`Self::finish_session_scan`]
    /// once the scan actually completes so a failed scan can be retried.
    pub fn session_scan_due(&self, now_ms: i64) -> bool {
        let last = *lock_generic(&self.last_session_scan);
        should_scan_sessions(now_ms, last)
    }

    /// Record the outcome of a session touch scan.
    ///
    /// Only successful scans advance the throttle window; failed scans leave it
    /// untouched so the next trigger retries instead of waiting a full interval.
    pub fn finish_session_scan(&self, now_ms: i64, succeeded: bool) {
        if !succeeded {
            return;
        }
        let mut last = lock_generic(&self.last_session_scan);
        if now_ms > *last {
            *last = now_ms;
        }
    }

    fn log_gate_skipped(session_id: &str, reason: &str, config: &DreamConfig) {
        agent_telemetry::event!(Debug, "auto_dream.gate.skipped", session_id = &session_id);
        debug!(
            target: "codeagent_memory_dream",
            session_id,
            reason,
            min_hours = config.schedule.min_hours,
            min_sessions = config.schedule.min_sessions,
            "auto_dream.gate.skipped"
        );
    }

    /// Cheapest-first schedule evaluation including lock acquisition.
    pub fn prepare_schedule(
        &self,
        memory_dir: &str,
        now_ms: i64,
        touched_sessions: u32,
        probe: &dyn crate::memory_dream::lock::ProcessProbe,
    ) -> (DreamGateDecision, Option<i64>) {
        let config = self.config();
        if !self.is_gate_open() {
            Self::log_gate_skipped("", "disabled", &config);
            return (
                DreamGateDecision {
                    allowed: false,
                    reason: DreamGateReason::Disabled,
                },
                None,
            );
        }
        let last = schedule_last_consolidated_at(memory_dir, now_ms, config.lock_stale_ms, probe);
        let preliminary = gate_schedule_decision(
            now_ms,
            last,
            touched_sessions,
            false,
            &config.schedule,
            config.auto_memory_enabled && !config.remote,
            config.auto_dream_enabled,
        );
        if preliminary.reason != DreamGateReason::LockHeld {
            Self::log_gate_skipped("", preliminary.reason.as_str(), &config);
            return (preliminary, None);
        }
        match try_acquire_consolidation_lock(memory_dir, now_ms, config.lock_stale_ms, probe) {
            Some(prior) => (
                DreamGateDecision {
                    allowed: true,
                    reason: DreamGateReason::Allowed,
                },
                Some(prior),
            ),
            None => {
                Self::log_gate_skipped("", DreamGateReason::LockHeld.as_str(), &config);
                agent_telemetry::event!(Debug, "auto_dream.lock.acquire.failed");
                tracing::debug!(
                    target: "codeagent_memory_dream",
                    reason = "lock_held",
                    "auto_dream.lock.acquire.failed"
                );
                (
                    DreamGateDecision {
                        allowed: false,
                        reason: DreamGateReason::LockHeld,
                    },
                    None,
                )
            }
        }
    }

    /// Collect activity from indexes and stats.
    pub fn collect_activity(
        &self,
        memory_dir: &str,
        since_ms: i64,
        before: &ExperienceIndex,
        after: &ExperienceIndex,
        stats: &MemoryStats,
    ) -> DreamActivity {
        activity::collect_activity(memory_dir, since_ms, before, after, stats)
    }

    /// Run one consolidation task after lock acquisition.
    pub async fn run_dream_task(
        &self,
        request: DreamRequest,
        executor: &dyn DreamExecutor,
    ) -> Result<DreamRunSummary, MemoryError> {
        let start = Instant::now();
        self.tasks
            .register(&request.operation_id, vec![request.session_id.clone()]);
        self.events.emit_started(EventDreamStartedProperties {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            hours_since: request.hours_since,
            sessions_reviewing: request.sessions_reviewing,
        });
        agent_telemetry::event!(Info, "auto_dream.started", session_id = &request.session_id);
        let mut guard = DreamTaskGuard::new(
            &request.memory_dir,
            &request.session_id,
            &request.operation_id,
            request.prior_mtime_ms,
            &self.events,
            &self.tasks,
        );
        tracing::info!(
            target: "codeagent_memory_dream",
            session_id = %request.session_id,
            operation_id = %request.operation_id,
            hours_since = request.hours_since,
            sessions_reviewing = request.sessions_reviewing,
            "auto_dream.started"
        );
        let before_index = read_index_file(&request.memory_dir);
        let before_files = snapshot_memory_files(&request.memory_dir);
        let prompt = build_consolidation_prompt(&request.memory_dir, None);
        let mut run_request = request.clone();
        run_request.prompt = prompt;
        let result = self.invoke_executor(&run_request, executor).await;
        match result {
            Err(error) => {
                guard.disarm();
                self.fail_task(&request, &error);
                Err(error)
            }
            Ok(outcome) => {
                guard.disarm();
                let summary =
                    self.complete_task(&request, &outcome, before_index, before_files, start);
                Ok(summary)
            }
        }
    }

    async fn invoke_executor(
        &self,
        request: &DreamRequest,
        executor: &dyn DreamExecutor,
    ) -> Result<DreamExecutionOutcome, MemoryError> {
        let timeout_ms = self.config().timeout_ms;
        let future = executor.consolidate(request.clone());
        if timeout_ms == 0_u64 {
            return future.await;
        }
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), future).await {
            Ok(result) => result,
            Err(_) => Err(MemoryError::Internal("dream timeout".into())),
        }
    }

    fn fail_task(&self, request: &DreamRequest, error: &MemoryError) {
        rollback_consolidation_lock(&request.memory_dir, request.prior_mtime_ms);
        let raw = error.message().unwrap_or_else(|| error.kind().to_owned());
        let message = redact_error(&raw);
        let _ = self
            .tasks
            .finish(&request.operation_id, DreamTaskStatus::Failed);
        self.events.emit_failed(EventDreamFailedProperties {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            error: Some(message.clone()),
        });
        agent_telemetry::event!(Warn, "auto_dream.failed", session_id = &request.session_id);
        tracing::warn!(
            target: "codeagent_memory_dream",
            session_id = %request.session_id,
            operation_id = %request.operation_id,
            error = %message,
            "auto_dream.failed"
        );
    }

    fn complete_task(
        &self,
        request: &DreamRequest,
        outcome: &DreamExecutionOutcome,
        before_index: ExperienceIndex,
        before_files: std::collections::HashMap<String, (i64, u64)>,
        start: Instant,
    ) -> DreamRunSummary {
        self.tasks.update_phase(
            &request.operation_id,
            context_management_contracts::memory::DreamPhase::Updating,
            u32::try_from(outcome.files_touched.len()).unwrap_or(u32::MAX),
        );
        for turn in &outcome.turns {
            self.tasks.add_turn(&request.operation_id, turn.clone());
        }
        let turns: Vec<String> = outcome.turns.iter().map(|turn| turn.text.clone()).collect();
        self.events.emit_progress(EventDreamProgressProperties {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            turns,
            files_touched: outcome.files_touched.clone(),
            sessions_reviewing: request.sessions_reviewing,
        });
        let after_index = read_index_file(&request.memory_dir);
        let stats = self.stats_map(&request.memory_dir);
        let activity = activity::collect_activity(
            &request.memory_dir,
            request.prior_mtime_ms,
            &before_index,
            &after_index,
            &stats,
        );
        let report = activity::generate_report(&activity);
        let date = format_date_utc(request.now_ms);
        if let Err(error) = activity::write_report(&request.memory_dir, &date, &report) {
            agent_telemetry::event!(Warn, "memory_dream_report_write_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = error.kind(),
                "memory_dream_report_write_failed"
            );
        }
        if let Err(error) = rebuild_experience_index_files(&request.memory_dir) {
            agent_telemetry::event!(Warn, "memory_dream_index_rebuild_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = error.kind(),
                "memory_dream_index_rebuild_failed"
            );
        }
        if let Err(error) = validate_memory_index(&request.memory_dir) {
            agent_telemetry::event!(Warn, "memory_dream_validate_index_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = error.kind(),
                "memory_dream_validate_index_failed"
            );
        }
        self.cleanup_stats(&request.memory_dir);
        let after_files = snapshot_memory_files(&request.memory_dir);
        let changed = diff_changed_files(&before_files, &after_files);
        for relative in &changed {
            let path = std::path::Path::new(&request.memory_dir).join(relative);
            let memory_type = memory_type_of_file(&path);
            self.events
                .emit_write(&request.memory_dir, relative, &memory_type);
        }
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let files_touched_count = u32::try_from(changed.len()).unwrap_or(u32::MAX);
        let _ = self
            .tasks
            .finish(&request.operation_id, DreamTaskStatus::Completed);
        self.events.emit_completed(EventDreamCompletedProperties {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            duration_ms: duration_ms as f64,
            files_touched_count: files_touched_count as f64,
            tool_use_count: outcome.tool_use_count as f64,
        });
        agent_telemetry::event!(
            Info,
            "auto_dream.completed",
            session_id = &request.session_id
        );
        info!(
            target: "codeagent_memory_dream",
            session_id = %request.session_id,
            operation_id = %request.operation_id,
            duration_ms,
            files_touched_count,
            tool_use_count = outcome.tool_use_count,
            "auto_dream.completed"
        );
        DreamRunSummary {
            report,
            activity,
            duration_ms,
            files_touched_count,
            tool_use_count: outcome.tool_use_count,
            written_files: changed,
        }
    }

    fn cleanup_stats(&self, memory_dir: &str) {
        let Some(stats) = self.stats.as_ref() else {
            return;
        };
        let existing: HashSet<String> = snapshot_memory_files(memory_dir).into_keys().collect();
        if let Err(error) = stats.cleanup_orphaned_stats(memory_dir, &existing) {
            agent_telemetry::event!(Warn, "memory_dream_stats_cleanup_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = error.kind(),
                "memory_dream_stats_cleanup_failed"
            );
        }
        if let Err(error) = stats.merge_archived_stats(memory_dir) {
            agent_telemetry::event!(Warn, "memory_dream_stats_merge_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = error.kind(),
                "memory_dream_stats_merge_failed"
            );
        }
    }

    /// Emit an aborted event (used for cancelled tasks).
    pub fn emit_aborted(&self, session_id: &str, operation_id: &str) {
        emit_aborted_event(&self.events, session_id, operation_id);
    }

    /// Public snapshot of one task state.
    pub fn task_state(
        &self,
        operation_id: &str,
    ) -> Option<context_management_contracts::memory::DreamTaskState> {
        self.tasks.get(operation_id)
    }

    /// Emit timestamp helper for event envelopes.
    pub fn event_timestamp(&self) -> String {
        format_rfc3339_ms(self.now_ms())
    }
}

/// Service trait helper to convert schedule config for tests/plugin.
pub fn schedule_decision_for(
    now_ms: i64,
    last_consolidated_at_ms: i64,
    touched_sessions: u32,
    lock_acquired: bool,
    schedule: &DreamScheduleConfig,
    auto_memory_enabled: bool,
    auto_dream_enabled: bool,
) -> DreamGateDecision {
    gate_schedule_decision(
        now_ms,
        last_consolidated_at_ms,
        touched_sessions,
        lock_acquired,
        schedule,
        auto_memory_enabled,
        auto_dream_enabled,
    )
}

/// Probe helper used by tests.
pub fn process_probe() -> impl crate::memory_dream::lock::ProcessProbe {
    default_process_probe()
}
