//! Extraction coordinator, session state, turn-end flow and event/message ports.

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, RwLock},
    time::{Duration, Instant},
};

use context_management_contracts::{
    CancellationToken,
    memory::{
        CircuitBreakerState, CoveredRange, EXTRACTOR_ALLOWED_TOOL_NAMES, GateDecision, GateInput,
        GateReason, GateResult, GateSignalValues, MemoryDeletePayload, MemoryEliminateService,
        MemoryError, MemoryStats, MemoryStatsService, MemoryTranscriptMessage, MemoryWritePayload,
        TriggerSource,
    },
};
use tracing::{debug, warn};

use crate::memory_auto_workspace::delta::construct_eligible_delta;
use crate::memory_auto_workspace::{
    AutoWorkspaceConfig,
    executor::{
        ExtractionOutcome, ExtractionRequest, ForkExecutor, build_extract_prompt_for_directory,
        sanitize_written_paths,
    },
    gate::{
        check_circuit_breaker, compute_gate_signals, evaluate_gate, is_abort_error, record_failure,
        record_success,
    },
    paths::resolve_memory_dir,
    prompt::{
        MAX_SCAN_FILES, diff_written_files, memory_type_of_file, scan_memory_directory,
        snapshot_memory_files, validate_memory_index,
    },
};

/// Event emission port.
pub trait MemoryAutoWorkspaceEventEmitter: Send + Sync {
    /// Emit `memory-management/memory.write`.
    fn emit_write(&self, payload: MemoryWritePayload);
    /// Emit `memory-management/memory.delete`.
    fn emit_delete(&self, payload: MemoryDeletePayload);
}

/// No-op event emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMemoryAutoWorkspaceEventEmitter;

impl MemoryAutoWorkspaceEventEmitter for NoopMemoryAutoWorkspaceEventEmitter {
    fn emit_write(&self, _: MemoryWritePayload) {}
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

/// System message port (memory_saved / experience_saved).
pub trait SessionSystemMessageEmitter: Send + Sync {
    /// Append a system message for a session.
    fn append_system_message<'a>(
        &'a self,
        session_id: &'a str,
        subtype: &'a str,
        text: String,
    ) -> context_management_contracts::BoxFuture<'a, ()>;
}

/// No-op message emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopSessionSystemMessageEmitter;

impl SessionSystemMessageEmitter for NoopSessionSystemMessageEmitter {
    fn append_system_message<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: String,
    ) -> context_management_contracts::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// Turn-end extraction request.
#[derive(Debug, Clone)]
pub struct TurnEndRequest {
    /// Session id.
    pub session_id: String,
    /// Working directory.
    pub directory: String,
    /// Memory directory.
    pub memory_dir: String,
    /// Raw delta messages.
    pub raw_delta: Vec<MemoryTranscriptMessage>,
    /// Context pressure ratio.
    pub context_pressure_ratio: f64,
    /// Trigger source.
    pub trigger_source: TriggerSource,
    /// Clock value in Unix milliseconds.
    pub now_ms: i64,
    /// Whether the caller is a subagent.
    pub is_subagent: bool,
    /// Cancellation token.
    pub signal: CancellationToken,
}

/// Result of one turn-end flow.
#[derive(Debug, Clone)]
pub struct GateOutcome {
    /// Gate decision result.
    pub gate: GateResult,
    /// Whether extraction ran successfully.
    pub extracted: bool,
    /// Written topic files.
    pub written_files: Vec<String>,
    /// Whether main-agent memory write mutual exclusion skipped the fork.
    pub mutual_exclusion: bool,
    /// Whether the directory manifest scan timed out.
    pub scan_timed_out: bool,
}

#[derive(Debug, Clone, Default)]
struct SessionState {
    covered: CoveredRange,
    breaker: CircuitBreakerState,
    turns_since_last_extraction: u32,
    in_progress: bool,
}

/// Memory auto-workspace business service.
#[derive(Clone)]
pub struct MemoryAutoWorkspace {
    config: Arc<RwLock<AutoWorkspaceConfig>>,
    sessions: Arc<Mutex<Vec<(String, SessionState)>>>,
    events: Arc<dyn MemoryAutoWorkspaceEventEmitter>,
    messages: Arc<dyn SessionSystemMessageEmitter>,
    eliminate: Option<Arc<MemoryEliminateService>>,
    stats: Option<Arc<MemoryStatsService>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Default)]
struct MemoryDirectoryBackup {
    files: HashMap<PathBuf, Vec<u8>>,
    dirs: HashSet<PathBuf>,
}

fn relative_path(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

fn collect_backup_files(root: &Path, dir: &Path, backup: &mut MemoryDirectoryBackup) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            backup.dirs.insert(relative_path(root, &path));
            collect_backup_files(root, &path, backup);
        } else if file_type.is_file()
            && let Ok(content) = fs::read(&path)
        {
            backup.files.insert(relative_path(root, &path), content);
        }
    }
}

fn capture_memory_backup(memory_dir: &str) -> MemoryDirectoryBackup {
    let root = Path::new(memory_dir);
    let mut backup = MemoryDirectoryBackup::default();
    if root.is_dir() {
        collect_backup_files(root, root, &mut backup);
    }
    backup
}

fn collect_current_paths(
    root: &Path,
    dir: &Path,
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let relative = relative_path(root, &path);
        if file_type.is_dir() {
            dirs.push(relative);
            collect_current_paths(root, &path, files, dirs);
        } else if file_type.is_file() {
            files.push(relative);
        }
    }
}

fn rollback_memory_backup(memory_dir: &str, backup: &MemoryDirectoryBackup) -> bool {
    let root = Path::new(memory_dir);
    let mut ok = true;
    let mut current_files = Vec::new();
    let mut current_dirs = Vec::new();
    collect_current_paths(root, root, &mut current_files, &mut current_dirs);
    for relative in &current_files {
        if backup.files.contains_key(relative) {
            continue;
        }
        let path = root.join(relative);
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            ok = false;
        }
    }
    for (relative, content) in &backup.files {
        let path = root.join(relative);
        let needs_restore = match fs::read(&path) {
            Ok(current) => current != *content,
            Err(_) => true,
        };
        if !needs_restore {
            continue;
        }
        if let Some(parent) = path.parent()
            && fs::create_dir_all(parent).is_err()
        {
            ok = false;
            continue;
        }
        if fs::write(&path, content).is_err() {
            ok = false;
        }
    }
    for relative in &backup.dirs {
        let path = root.join(relative);
        if !path.is_dir() && fs::create_dir_all(&path).is_err() {
            ok = false;
        }
    }
    current_dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for relative in current_dirs {
        if backup.dirs.contains(&relative) {
            continue;
        }
        let path = root.join(&relative);
        let _ = fs::remove_dir(&path);
    }
    ok
}

fn session_hash(session_id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    session_id.hash(&mut hasher);
    hasher.finish()
}

fn skip_outcome(reason: GateReason, input: &GateInput) -> GateOutcome {
    GateOutcome {
        gate: GateResult {
            decision: GateDecision::Skip,
            reason,
            signals: GateSignalValues {
                delta_tokens: input.delta_tokens,
                context_pressure_ratio: input.context_pressure_ratio,
                signal_type: reason.as_str().to_owned(),
            },
        },
        extracted: false,
        written_files: Vec::new(),
        mutual_exclusion: false,
        scan_timed_out: false,
    }
}

impl MemoryAutoWorkspace {
    /// Create the service with a configuration snapshot.
    pub fn new(config: AutoWorkspaceConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            sessions: Arc::new(Mutex::new(Vec::new())),
            events: Arc::new(NoopMemoryAutoWorkspaceEventEmitter),
            messages: Arc::new(NoopSessionSystemMessageEmitter),
            eliminate: None,
            stats: None,
        }
    }

    /// Attach an event emitter.
    pub fn with_event_emitter(mut self, events: Arc<dyn MemoryAutoWorkspaceEventEmitter>) -> Self {
        self.events = events;
        self
    }

    /// Attach a system message emitter.
    pub fn with_message_emitter(mut self, messages: Arc<dyn SessionSystemMessageEmitter>) -> Self {
        self.messages = messages;
        self
    }

    /// Attach optional eliminate and stats services.
    pub fn with_services(
        mut self,
        eliminate: Option<Arc<MemoryEliminateService>>,
        stats: Option<Arc<MemoryStatsService>>,
    ) -> Self {
        self.eliminate = eliminate;
        self.stats = stats;
        self
    }

    /// Current configuration snapshot.
    pub fn config(&self) -> AutoWorkspaceConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Update the configuration snapshot.
    pub fn update_config(&self, config: AutoWorkspaceConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Resolve the memory directory for a workspace directory.
    pub fn memory_dir_for_directory(&self, directory: &str) -> String {
        let config = self.config();
        resolve_memory_dir(directory, config.auto_memory_directory.as_deref())
    }

    /// Covered range state for one session.
    pub fn covered_range(&self, session_id: &str) -> CoveredRange {
        let sessions = lock(&self.sessions);
        sessions
            .iter()
            .find(|(id, _)| id == session_id)
            .map(|(_, state)| state.covered.clone())
            .unwrap_or_default()
    }

    /// Whether an extraction is in progress for one session.
    pub fn is_in_progress(&self, session_id: &str) -> bool {
        let sessions = lock(&self.sessions);
        sessions
            .iter()
            .find(|(id, _)| id == session_id)
            .is_some_and(|(_, state)| state.in_progress)
    }

    /// Drop all business state for a session.
    pub fn reset_session(&self, session_id: &str) {
        lock(&self.sessions).retain(|(id, _)| id != session_id);
    }

    /// Reconcile the cursor after compaction.
    pub fn reconcile_cursor(
        &self,
        session_id: &str,
        new_anchor_uuid: Option<&str>,
        remaining_ids: &[String],
    ) {
        let mut sessions = lock(&self.sessions);
        let state = Self::state_mut(&mut sessions, session_id);
        state.covered = crate::memory_auto_workspace::delta::reconcile_covered_range(
            &state.covered,
            new_anchor_uuid,
            remaining_ids,
        );
    }

    /// Record a covered range for a session.
    pub fn record_range(&self, session_id: &str, start_uuid: &str, end_uuid: &str) {
        let mut sessions = lock(&self.sessions);
        let state = Self::state_mut(&mut sessions, session_id);
        crate::memory_auto_workspace::delta::record_covered_range(
            &mut state.covered,
            start_uuid,
            end_uuid,
        );
    }

    fn state_mut<'a>(
        sessions: &'a mut Vec<(String, SessionState)>,
        session_id: &str,
    ) -> &'a mut SessionState {
        if let Some(index) = sessions.iter().position(|(id, _)| id == session_id) {
            return &mut sessions[index].1;
        }
        sessions.push((session_id.to_owned(), SessionState::default()));
        &mut sessions.last_mut().expect("just pushed").1
    }

    fn stats_map(&self, memory_dir: &str) -> MemoryStats {
        self.stats
            .as_ref()
            .and_then(|stats| stats.read_memory_stats(memory_dir).ok())
            .unwrap_or_default()
    }

    fn emit_gate_log(&self, session_id: &str, gate: &GateResult) {
        agent_telemetry::event!(Info, "auto_gate");
        tracing::info!(
            target: "codeagent_memory_auto_workspace",
            session_id_hash = session_hash(session_id),
            decision = ?gate.decision,
            reason = gate.reason.as_str(),
            delta_tokens = gate.signals.delta_tokens,
            context_pressure_ratio = gate.signals.context_pressure_ratio,
            signal_type = %gate.signals.signal_type,
            "auto_gate"
        );
    }

    fn finish_failure(&self, session_id: &str, now_ms: i64, cooldown_ms: i64, aborted: bool) {
        let mut sessions = lock(&self.sessions);
        let state = Self::state_mut(&mut sessions, session_id);
        state.in_progress = false;
        if !aborted {
            record_failure(&mut state.breaker, now_ms, cooldown_ms);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_success(
        &self,
        session_id: &str,
        now_ms: i64,
        compact_trigger: bool,
        eligible: &[MemoryTranscriptMessage],
    ) {
        let mut sessions = lock(&self.sessions);
        let state = Self::state_mut(&mut sessions, session_id);
        state.in_progress = false;
        record_success(&mut state.breaker);
        state.turns_since_last_extraction = 0_u32;
        if !compact_trigger {
            crate::memory_auto_workspace::delta::advance_cursor(&mut state.covered, eligible);
        }
        let _ = now_ms;
    }

    /// Run the turn-end guard chain, gate decision and extraction flow.
    pub async fn run_turn_end(
        &self,
        request: TurnEndRequest,
        executor: &dyn ForkExecutor,
    ) -> Result<GateOutcome, MemoryError> {
        let config = self.config();
        let empty_input = GateInput {
            config: config.gate.clone(),
            gate_enabled: config.auto_memory_enabled && config.memory_extract_enabled,
            ..GateInput::default()
        };
        if !empty_input.gate_enabled
            || request.is_subagent
            || crate::memory_auto_workspace::config::is_remote_without_memory_base()
        {
            return Ok(skip_outcome(GateReason::GateDisabled, &empty_input));
        }
        let (covered, mut breaker, turns) = {
            let mut sessions = lock(&self.sessions);
            let state = Self::state_mut(&mut sessions, &request.session_id);
            if state.in_progress {
                return Ok(skip_outcome(GateReason::GateDisabled, &empty_input));
            }
            if request.trigger_source == TriggerSource::OrdinaryTurn {
                state.turns_since_last_extraction =
                    state.turns_since_last_extraction.saturating_add(1_u32);
            }
            (
                state.covered.clone(),
                state.breaker.clone(),
                state.turns_since_last_extraction,
            )
        };
        let eligible = construct_eligible_delta(&request.raw_delta, &covered);
        let signals = compute_gate_signals(&eligible, request.context_pressure_ratio, &config.gate);
        let breaker_active =
            check_circuit_breaker(&mut breaker, request.now_ms, config.gate.cooldown_ms);
        let delta_tokens = crate::memory_auto_workspace::gate::estimate_delta_tokens(&eligible);
        let gate_input = GateInput {
            eligible_delta: eligible.clone(),
            delta_tokens,
            context_pressure_ratio: request.context_pressure_ratio,
            has_durable_signal: signals.has_durable_signal,
            has_task_boundary: signals.has_task_boundary,
            tool_calls_enough: signals.tool_calls_enough,
            context_pressure_high: Some(signals.context_pressure_high),
            cooldown_elapsed: true,
            trigger_source: request.trigger_source,
            config: config.gate.clone(),
            turns_since_last_extraction: turns,
            breaker_active,
            gate_enabled: true,
        };
        let gate = evaluate_gate(&gate_input);
        self.emit_gate_log(&request.session_id, &gate);
        {
            let mut sessions = lock(&self.sessions);
            let state = Self::state_mut(&mut sessions, &request.session_id);
            state.breaker = breaker;
        }
        if gate.decision == GateDecision::Skip {
            return Ok(GateOutcome {
                gate,
                extracted: false,
                written_files: Vec::new(),
                mutual_exclusion: false,
                scan_timed_out: false,
            });
        }
        if crate::memory_auto_workspace::delta::has_memory_writes_since(
            &eligible,
            &request.memory_dir,
        ) {
            let mut sessions = lock(&self.sessions);
            let state = Self::state_mut(&mut sessions, &request.session_id);
            state.turns_since_last_extraction = 0_u32;
            record_success(&mut state.breaker);
            crate::memory_auto_workspace::delta::advance_cursor(&mut state.covered, &eligible);
            agent_telemetry::event!(Debug, "memory_auto_workspace_main_agent_write_mutex");
            debug!(
                target: "codeagent_memory_auto_workspace",
                session_id_hash = session_hash(&request.session_id),
                "memory_auto_workspace_main_agent_write_mutex"
            );
            return Ok(GateOutcome {
                gate,
                extracted: false,
                written_files: Vec::new(),
                mutual_exclusion: true,
                scan_timed_out: false,
            });
        }
        {
            let mut sessions = lock(&self.sessions);
            let state = Self::state_mut(&mut sessions, &request.session_id);
            if state.in_progress {
                return Ok(skip_outcome(GateReason::GateDisabled, &empty_input));
            }
            state.in_progress = true;
        }
        self.extract_with_config(&request, &config, &eligible, gate, executor)
            .await
    }

    async fn extract_with_config(
        &self,
        request: &TurnEndRequest,
        config: &AutoWorkspaceConfig,
        eligible: &[MemoryTranscriptMessage],
        gate: GateResult,
        executor: &dyn ForkExecutor,
    ) -> Result<GateOutcome, MemoryError> {
        let ManifestScan::Ready(headers) = self.prepare_manifest(request, config) else {
            return Ok(GateOutcome {
                gate,
                extracted: false,
                written_files: Vec::new(),
                mutual_exclusion: false,
                scan_timed_out: true,
            });
        };
        let before = snapshot_memory_files(&request.memory_dir);
        let backup = capture_memory_backup(&request.memory_dir);
        let started = Instant::now();
        let result = self
            .invoke_executor(request, config, eligible, &headers, executor)
            .await;
        let completed_now_ms = request
            .now_ms
            .saturating_add(i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX));
        match result {
            Err(error) => {
                let aborted = request.signal.is_cancelled() || is_abort_error(&error);
                if !rollback_memory_backup(&request.memory_dir, &backup) {
                    warn!(
                        target: "codeagent_memory_auto_workspace",
                        session_id_hash = session_hash(&request.session_id),
                        "memory_auto_workspace_rollback_failed"
                    );
                }
                self.finish_failure(
                    &request.session_id,
                    completed_now_ms,
                    config.gate.cooldown_ms,
                    aborted,
                );
                agent_telemetry::event!(Warn, "memory_auto_workspace_extraction_failed");
                warn!(
                    target: "codeagent_memory_auto_workspace",
                    session_id_hash = session_hash(&request.session_id),
                    error_kind = error.kind(),
                    "memory_auto_workspace_extraction_failed"
                );
                Err(error)
            }
            Ok(outcome) => {
                let written = self.finalize_success(request, eligible, before, outcome);
                if !written.is_empty() {
                    let text = format!("memory_saved: {}", written.join(", "));
                    self.messages
                        .append_system_message(&request.session_id, "memory_saved", text)
                        .await;
                }
                Ok(GateOutcome {
                    gate,
                    extracted: true,
                    written_files: written,
                    mutual_exclusion: false,
                    scan_timed_out: false,
                })
            }
        }
    }

    fn prepare_manifest(
        &self,
        request: &TurnEndRequest,
        config: &AutoWorkspaceConfig,
    ) -> ManifestScan {
        if let Some(eliminate) = self.eliminate.as_ref()
            && let Err(error) =
                eliminate.enforce_memory_limit(&request.memory_dir, CancellationToken::new())
        {
            agent_telemetry::event!(Warn, "memory_auto_workspace_enforce_limit_failed");
            warn!(
                target: "codeagent_memory_auto_workspace",
                error_kind = error.kind(),
                "memory_auto_workspace_enforce_limit_failed"
            );
        }
        let stats_map = self.stats_map(&request.memory_dir);
        let scan = scan_memory_directory(
            &request.memory_dir,
            &stats_map,
            config.scan_timeout_ms,
            MAX_SCAN_FILES,
        );
        if scan.timed_out {
            agent_telemetry::event!(Warn, "memory.scan.timeout");
            warn!(
                target: "codeagent_memory_auto_workspace",
                session_id_hash = session_hash(&request.session_id),
                "memory.scan.timeout"
            );
            self.finish_failure(
                &request.session_id,
                request.now_ms,
                config.gate.cooldown_ms,
                true,
            );
            return ManifestScan::TimedOut;
        }
        ManifestScan::Ready(scan.headers)
    }

    async fn invoke_executor(
        &self,
        request: &TurnEndRequest,
        config: &AutoWorkspaceConfig,
        eligible: &[MemoryTranscriptMessage],
        headers: &[context_management_contracts::memory::MemoryHeader],
        executor: &dyn ForkExecutor,
    ) -> Result<ExtractionOutcome, MemoryError> {
        let prompt = build_extract_prompt_for_directory(
            &request.directory,
            &request.memory_dir,
            eligible,
            headers,
        );
        let extraction_request = ExtractionRequest {
            session_id: request.session_id.clone(),
            directory: request.directory.clone(),
            memory_dir: request.memory_dir.clone(),
            prompt,
            max_turns: 5_u32,
            idle_timeout_ms: config.idle_timeout_ms,
            allowed_tools: EXTRACTOR_ALLOWED_TOOL_NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        };
        if !config.headless {
            return executor.extract(extraction_request).await;
        }
        let timeout_ms = u64::try_from(config.idle_timeout_ms.max(1_i64)).unwrap_or(u64::MAX);
        match tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            executor.extract(extraction_request),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(MemoryError::Internal("fork idle timeout".into())),
        }
    }

    fn finalize_success(
        &self,
        request: &TurnEndRequest,
        eligible: &[MemoryTranscriptMessage],
        before: std::collections::HashMap<String, (i64, u64)>,
        outcome: ExtractionOutcome,
    ) -> Vec<String> {
        self.finish_success(
            &request.session_id,
            request.now_ms,
            request.trigger_source == TriggerSource::Compact,
            eligible,
        );
        let after = snapshot_memory_files(&request.memory_dir);
        let mut written = diff_written_files(&before, &after);
        written.extend(sanitize_written_paths(
            &outcome.written_files,
            &request.memory_dir,
        ));
        written.sort();
        written.dedup();
        written.retain(|relative| Path::new(&request.memory_dir).join(relative).is_file());
        if let Err(error) = validate_memory_index(&request.memory_dir) {
            agent_telemetry::event!(Warn, "memory_auto_workspace_validate_index_failed");
            warn!(
                target: "codeagent_memory_auto_workspace",
                error_kind = error.kind(),
                "memory_auto_workspace_validate_index_failed"
            );
        }
        for relative in &written {
            let path = Path::new(&request.memory_dir).join(relative);
            let memory_type = memory_type_of_file(&path);
            self.events.emit_write(MemoryWritePayload {
                memory_dir: request.memory_dir.clone(),
                filename: relative.clone(),
                memory_type,
            });
        }
        written
    }
}

enum ManifestScan {
    TimedOut,
    Ready(Vec<context_management_contracts::memory::MemoryHeader>),
}
