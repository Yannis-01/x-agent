//! Experience extraction coordinator, per-session state and event/message ports.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, RwLock},
    time::Duration,
};

use context_management_contracts::memory::{
    ExperienceExtractionState, MAX_EXPERIENCES_PER_SESSION, MAX_TRAILING_RUNS, MemoryDeletePayload,
    MemoryError, MemoryWritePayload, PendingContext,
};
use context_management_contracts::{BoxFuture, CancellationToken};
use tracing::warn;

use crate::memory_auto_experience::{
    AutoExperienceConfig,
    config::read_auto_experience_config,
    prompt::{
        build_experience_extract_prompt, extract_written_paths, read_existing_experiences,
        sanitize_written_paths, snapshot_experience_files, validate_memory_index,
    },
    state::{begin_or_coalesce, finish_and_next},
    telemetry::{emit_extract_complete, emit_extract_error},
};

/// Memory event emission port.
pub trait MemoryWriteEmitter: Send + Sync {
    /// Emit `memory-management/memory.write`.
    fn emit_write(&self, payload: MemoryWritePayload);
    /// Emit `memory-management/memory.delete`.
    fn emit_delete(&self, payload: MemoryDeletePayload);
}

/// No-op event emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMemoryWriteEmitter;

impl MemoryWriteEmitter for NoopMemoryWriteEmitter {
    fn emit_write(&self, _: MemoryWritePayload) {}
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

/// System message port for `experience_saved`.
pub trait ExperienceSystemMessageEmitter: Send + Sync {
    /// Append a system message for a session.
    fn append_system_message<'a>(
        &'a self,
        session_id: &'a str,
        subtype: &'a str,
        text: String,
    ) -> BoxFuture<'a, ()>;
}

/// No-op message emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopExperienceSystemMessageEmitter;

impl ExperienceSystemMessageEmitter for NoopExperienceSystemMessageEmitter {
    fn append_system_message<'a>(&'a self, _: &'a str, _: &'a str, _: String) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// Experience index maintenance port.
pub trait ExperienceIndexMaintainer: Send + Sync {
    /// Rebuild the experience indexes after extraction.
    fn rebuild(&self, memory_dir: &str) -> Result<(), MemoryError>;
}

/// No-op maintainer.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopExperienceIndexMaintainer;

impl ExperienceIndexMaintainer for NoopExperienceIndexMaintainer {
    fn rebuild(&self, _: &str) -> Result<(), MemoryError> {
        Ok(())
    }
}

/// Experience extractor request.
#[derive(Debug, Clone)]
pub struct ExperienceExtractionRequest {
    /// Session id.
    pub session_id: String,
    /// Working directory.
    pub directory: String,
    /// Memory directory.
    pub memory_dir: String,
    /// Extraction prompt.
    pub prompt: String,
    /// Max turns for the fork.
    pub max_turns: u32,
    /// Idle timeout in milliseconds.
    pub idle_timeout_ms: i64,
    /// Allowed tool names.
    pub allowed_tools: Vec<String>,
}

/// Experience extractor outcome.
#[derive(Debug, Clone, Default)]
pub struct ExperienceExtractionOutcome {
    /// Written experience files.
    pub written_files: Vec<String>,
    /// Summary text.
    pub summary: Option<String>,
}

/// Experience extraction fork port.
pub trait ExperienceExecutor: Send + Sync {
    /// Run one experience extraction fork.
    fn extract<'a>(
        &'a self,
        request: ExperienceExtractionRequest,
    ) -> BoxFuture<'a, Result<ExperienceExtractionOutcome, MemoryError>>;
}

/// No-op experience executor.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopExperienceExecutor;

impl ExperienceExecutor for NoopExperienceExecutor {
    fn extract<'a>(
        &'a self,
        _: ExperienceExtractionRequest,
    ) -> BoxFuture<'a, Result<ExperienceExtractionOutcome, MemoryError>> {
        Box::pin(async { Ok(ExperienceExtractionOutcome::default()) })
    }
}

/// Turn-end experience extraction request.
#[derive(Debug, Clone)]
pub struct ExperienceRunRequest {
    /// Session id.
    pub session_id: String,
    /// Working directory.
    pub directory: String,
    /// Memory directory.
    pub memory_dir: String,
    /// Trajectory messages.
    pub messages: Vec<context_management_contracts::memory::MemoryTranscriptMessage>,
    /// Clock value in Unix milliseconds.
    pub now_ms: i64,
    /// Whether the caller is a subagent.
    pub is_subagent: bool,
    /// Cancellation token.
    pub signal: CancellationToken,
}

/// Result of a turn-end experience extraction flow.
#[derive(Debug, Clone, Default)]
pub struct ExperienceRunOutcome {
    /// Whether experience files were written.
    pub extracted: bool,
    /// Written experience files.
    pub written_files: Vec<String>,
    /// Whether the request was coalesced into an in-progress run.
    pub coalesced: bool,
}

/// Experience auto-extraction service.
#[derive(Clone)]
pub struct MemoryAutoExperience {
    config: Arc<RwLock<AutoExperienceConfig>>,
    states: Arc<Mutex<HashMap<String, ExperienceExtractionState>>>,
    events: Arc<dyn MemoryWriteEmitter>,
    messages: Arc<dyn ExperienceSystemMessageEmitter>,
    maintainer: Arc<dyn ExperienceIndexMaintainer>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl MemoryAutoExperience {
    /// Create with configuration.
    pub fn new(config: AutoExperienceConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            states: Arc::new(Mutex::new(HashMap::new())),
            events: Arc::new(NoopMemoryWriteEmitter),
            messages: Arc::new(NoopExperienceSystemMessageEmitter),
            maintainer: Arc::new(NoopExperienceIndexMaintainer),
        }
    }

    /// Attach event emitter.
    pub fn with_event_emitter(mut self, events: Arc<dyn MemoryWriteEmitter>) -> Self {
        self.events = events;
        self
    }

    /// Attach system message emitter.
    pub fn with_message_emitter(
        mut self,
        messages: Arc<dyn ExperienceSystemMessageEmitter>,
    ) -> Self {
        self.messages = messages;
        self
    }

    /// Attach index maintainer.
    pub fn with_maintainer(mut self, maintainer: Arc<dyn ExperienceIndexMaintainer>) -> Self {
        self.maintainer = maintainer;
        self
    }

    /// Current configuration.
    pub fn config(&self) -> AutoExperienceConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Update configuration.
    pub fn update_config(&self, config: AutoExperienceConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Re-read configuration from the settings provider.
    pub async fn refresh_config(
        &self,
        provider: Option<&configuration_and_feature_flags_contracts::services::SettingsProvider>,
    ) {
        let fresh = read_auto_experience_config(provider, &self.config()).await;
        self.update_config(fresh);
    }

    /// State snapshot for one session.
    pub fn state_snapshot(&self, session_id: &str) -> ExperienceExtractionState {
        lock(&self.states)
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Reset all state for a session.
    pub fn reset_session(&self, session_id: &str) {
        lock(&self.states).remove(session_id);
    }

    /// Build the three-step extraction prompt.
    pub fn build_extract_prompt(
        &self,
        memory_dir: &str,
        trajectory: &[context_management_contracts::memory::MemoryTranscriptMessage],
        existing_experiences: &[String],
    ) -> String {
        build_experience_extract_prompt(memory_dir, trajectory, existing_experiences)
    }

    /// Validate the memory index.
    pub fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        validate_memory_index(memory_dir)
    }

    /// Find written experience file paths.
    pub fn extract_written_paths(&self, before: &[String], after: &[String]) -> Vec<String> {
        extract_written_paths(before, after)
    }

    /// Run one turn-end experience extraction with coalescing.
    pub async fn run_extraction(
        &self,
        request: ExperienceRunRequest,
        executor: &dyn ExperienceExecutor,
    ) -> Result<ExperienceRunOutcome, MemoryError> {
        let config = self.config();
        if !config.auto_memory_enabled || !config.experience_enabled || request.is_subagent {
            return Ok(ExperienceRunOutcome::default());
        }
        let pending = PendingContext {
            session_id: request.session_id.clone(),
            memory_dir: request.memory_dir.clone(),
            directory: request.directory.clone(),
            messages: request.messages.clone(),
            reason: "turn_end".into(),
            queued_at_ms: request.now_ms,
        };
        let should_run = {
            let mut states = lock(&self.states);
            let state = states.entry(request.session_id.clone()).or_default();
            begin_or_coalesce(state, pending)
        };
        if !should_run {
            return Ok(ExperienceRunOutcome {
                coalesced: true,
                ..ExperienceRunOutcome::default()
            });
        }
        let mut current = request;
        let mut merged = ExperienceRunOutcome::default();
        loop {
            let outcome = match self.run_one(&current, &config, executor).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    let mut states = lock(&self.states);
                    if let Some(state) = states.get_mut(&current.session_id) {
                        state.in_progress = false;
                    }
                    return Err(error);
                }
            };
            merged.extracted |= outcome.extracted;
            for file in outcome.written_files {
                if !merged.written_files.contains(&file) {
                    merged.written_files.push(file);
                }
            }
            let next = {
                let mut states = lock(&self.states);
                let state = states.entry(current.session_id.clone()).or_default();
                finish_and_next(state, config.max_trailing_runs.max(1_u32))
            };
            let Some(pending) = next else {
                break;
            };
            current = ExperienceRunRequest {
                session_id: pending.session_id,
                directory: pending.directory,
                memory_dir: pending.memory_dir,
                messages: pending.messages,
                now_ms: pending.queued_at_ms,
                is_subagent: false,
                signal: CancellationToken::new(),
            };
        }
        Ok(merged)
    }

    async fn run_one(
        &self,
        request: &ExperienceRunRequest,
        config: &AutoExperienceConfig,
        executor: &dyn ExperienceExecutor,
    ) -> Result<ExperienceRunOutcome, MemoryError> {
        let before = snapshot_experience_files(&request.memory_dir);
        let existing = read_existing_experiences(&request.memory_dir);
        let prompt =
            build_experience_extract_prompt(&request.memory_dir, &request.messages, &existing);
        let extraction = ExperienceExtractionRequest {
            session_id: request.session_id.clone(),
            directory: request.directory.clone(),
            memory_dir: request.memory_dir.clone(),
            prompt,
            max_turns: 5_u32,
            idle_timeout_ms: config.idle_timeout_ms,
            allowed_tools: vec![
                "Read".into(),
                "Grep".into(),
                "Glob".into(),
                "Edit".into(),
                "Write".into(),
            ],
        };
        let result = if config.headless {
            let timeout_ms = u64::try_from(config.idle_timeout_ms.max(1_i64)).unwrap_or(u64::MAX);
            match tokio::time::timeout(
                Duration::from_millis(timeout_ms),
                executor.extract(extraction),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(MemoryError::Internal("fork idle timeout".into())),
            }
        } else {
            executor.extract(extraction).await
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                emit_extract_error(&request.session_id, "fork", error.kind());
                agent_telemetry::event!(Warn, "memory_auto_experience_extraction_failed");
                warn!(
                    target: "codeagent_memory_auto_experience",
                    error_kind = error.kind(),
                    "memory_auto_experience_extraction_failed"
                );
                return Err(error);
            }
        };
        let after = snapshot_experience_files(&request.memory_dir);
        let mut written = extract_written_paths(&before, &after);
        written.extend(sanitize_written_paths(
            &outcome.written_files,
            &request.memory_dir,
        ));
        written.sort();
        written.dedup();
        written.retain(|relative| {
            let path = Path::new(&request.memory_dir).join(relative);
            path.is_file()
        });
        enforce_experience_cap(&request.memory_dir, &before, &mut written);
        if written.is_empty() {
            return Ok(ExperienceRunOutcome::default());
        }
        if let Err(error) = validate_memory_index(&request.memory_dir) {
            agent_telemetry::event!(Warn, "memory_auto_experience_validate_index_failed");
            warn!(
                target: "codeagent_memory_auto_experience",
                error_kind = error.kind(),
                "memory_auto_experience_validate_index_failed"
            );
        }
        for relative in &written {
            self.events.emit_write(MemoryWritePayload {
                memory_dir: request.memory_dir.clone(),
                filename: relative.clone(),
                memory_type: "experience".into(),
            });
        }
        if let Err(error) = self.maintainer.rebuild(&request.memory_dir) {
            agent_telemetry::event!(Warn, "memory_auto_experience_index_rebuild_failed");
            warn!(
                target: "codeagent_memory_auto_experience",
                error_kind = error.kind(),
                "memory_auto_experience_index_rebuild_failed"
            );
        }
        let text = format!("experience_saved: {}", written.join(", "));
        self.messages
            .append_system_message(&request.session_id, "experience_saved", text)
            .await;
        emit_extract_complete(&request.session_id, written.len());
        Ok(ExperienceRunOutcome {
            extracted: true,
            written_files: written,
            coalesced: false,
        })
    }
}

/// Default trailing cap from contract.
pub const DEFAULT_MAX_TRAILING_RUNS: u32 = MAX_TRAILING_RUNS;

/// Keep at most `MAX_EXPERIENCES_PER_SESSION` newly written experience files, deleting only the
/// extra files created by this run and never touching files that existed before it.
pub(crate) fn enforce_experience_cap(
    memory_dir: &str,
    before: &[String],
    written: &mut Vec<String>,
) {
    let cap = usize::try_from(MAX_EXPERIENCES_PER_SESSION).unwrap_or(usize::MAX);
    let mut kept = Vec::with_capacity(written.len());
    let mut created = 0_usize;
    for relative in written.drain(..) {
        if before.iter().any(|existing| existing == &relative) {
            kept.push(relative);
            continue;
        }
        if created >= cap {
            let path = Path::new(memory_dir).join(&relative);
            if let Err(error) = std::fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                warn!(
                    target: "codeagent_memory_auto_experience",
                    error_kind = ?error.kind(),
                    "memory_auto_experience_overflow_remove_failed"
                );
            }
            continue;
        }
        created += 1_usize;
        kept.push(relative);
    }
    *written = kept;
}
