//! Experience memory service implementation.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use context_management_contracts::CancellationToken;
use context_management_contracts::memory::{
    DegradeReason, ExperienceFile, ExperienceFrontmatterMeta, ExperienceIndex, ExperienceListItem,
    ExperienceListResult, ExperienceRetrieveOptions, FeedbackResult, FeedbackType, LexicalIndex,
    MemoryDeletePayload, MemoryError, MemoryExperienceApi, MemoryExperienceFeedbackAppliedPayload,
    MemoryExperienceInjectCompletedPayload, MemoryRecallPayload, MemoryStatsService,
    RetrievalResult, RetrieveExitReason,
};
use tracing::warn;

use crate::memory_experience::{
    config::MemoryExperienceConfig,
    constants::{MIN_STAGE1_SCORE, low_quality_penalty},
    feedback, index,
    prefetch::parse_recall_v2_flag,
    preprocess::preprocess_query,
    retrieval::{render_injection, retrieve_v1, retrieve_v2},
    telemetry::emit_retrieve_telemetry,
};

/// Event emitter port for experience memory.
pub trait MemoryExperienceEventEmitter: Send + Sync {
    /// Emit `memory-management/memory.recall`.
    fn emit_recall(&self, payload: MemoryRecallPayload);
    /// Emit `memory-management/memory.experience_inject.completed`.
    fn emit_inject_completed(&self, payload: MemoryExperienceInjectCompletedPayload);
    /// Emit `memory-management/memory.experience_feedback.applied`.
    fn emit_feedback_applied(&self, payload: MemoryExperienceFeedbackAppliedPayload);
    /// Emit `memory-management/memory.delete`.
    fn emit_delete(&self, payload: MemoryDeletePayload);
}

/// No-op emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMemoryExperienceEventEmitter;

impl MemoryExperienceEventEmitter for NoopMemoryExperienceEventEmitter {
    fn emit_recall(&self, _: MemoryRecallPayload) {}
    fn emit_inject_completed(&self, _: MemoryExperienceInjectCompletedPayload) {}
    fn emit_feedback_applied(&self, _: MemoryExperienceFeedbackAppliedPayload) {}
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

/// Experience memory service.
#[derive(Clone)]
pub struct MemoryExperience {
    config: MemoryExperienceConfig,
    stats: Option<Arc<MemoryStatsService>>,
    events: Arc<dyn MemoryExperienceEventEmitter>,
    hit_paths: Arc<Mutex<Vec<String>>>,
}

impl MemoryExperience {
    /// Create a service with configuration.
    pub fn new(config: MemoryExperienceConfig) -> Self {
        Self {
            config,
            stats: None,
            events: Arc::new(NoopMemoryExperienceEventEmitter),
            hit_paths: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Attach the statistics service.
    pub fn with_stats_service(mut self, stats: Arc<MemoryStatsService>) -> Self {
        self.stats = Some(stats);
        self
    }

    /// Attach an event emitter.
    pub fn with_event_emitter(mut self, events: Arc<dyn MemoryExperienceEventEmitter>) -> Self {
        self.events = events;
        self
    }

    /// Current configuration.
    pub fn config(&self) -> &MemoryExperienceConfig {
        &self.config
    }

    /// Whether V2 recall is enabled.
    pub fn is_memory_recall_v2_enabled(&self) -> bool {
        match self.config.force_v2 {
            Some(value) => value,
            None => parse_recall_v2_flag(
                crate::memory_experience::env_access::var("MEMORY_RECALL_V2").as_deref(),
            ),
        }
    }

    /// Retrieve relevant experiences with V1/V2 dispatch and timeout checks.
    pub fn retrieve_experiences(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError> {
        let start = Instant::now();
        let result = self.retrieve_experiences_inner(query, memory_dir, options);
        let telemetry_result = match &result {
            Ok(value) => value.clone(),
            Err(_) => empty_result(RetrieveExitReason::Error),
        };
        emit_retrieve_telemetry(&telemetry_result, elapsed_ms(start));
        result
    }

    /// Retrieve relevant experiences with true async timeout and cancellation.
    ///
    /// Slow blocking work runs on `spawn_blocking`; the caller is released at
    /// the V1/V2 deadline or when `cancel` fires, and the late result is dropped.
    pub async fn retrieve_experiences_async(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
        cancel: CancellationToken,
    ) -> Result<RetrievalResult, MemoryError> {
        let start = Instant::now();
        let v2 = self.is_memory_recall_v2_enabled();
        let timeout_ms = if v2 {
            self.config.timeout_v2_ms
        } else {
            self.config.timeout_v1_ms
        };
        if cancel.is_cancelled() {
            let result = empty_result(RetrieveExitReason::Error);
            emit_retrieve_telemetry(&result, elapsed_ms(start));
            return Ok(result);
        }
        let experience = self.clone();
        let query_owned = query.to_owned();
        let memory_dir_owned = memory_dir.to_owned();
        let delay_ms = self.config.retrieval_delay_ms;
        let task_cancel = cancel.clone();
        let mut join = tokio::task::spawn_blocking(move || {
            if let Some(delay_ms) = delay_ms {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            if task_cancel.is_cancelled() {
                return Ok(empty_result(RetrieveExitReason::Error));
            }
            experience.retrieve_experiences_inner(&query_owned, &memory_dir_owned, options)
        });
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(join);
                let result = empty_result(RetrieveExitReason::Error);
                emit_retrieve_telemetry(&result, elapsed_ms(start));
                return Ok(result);
            }
            joined = tokio::time::timeout(Duration::from_millis(timeout_ms), &mut join) => joined,
        };
        match outcome {
            Ok(Ok(result)) => {
                let telemetry_result = match &result {
                    Ok(value) => value.clone(),
                    Err(_) => empty_result(RetrieveExitReason::Error),
                };
                emit_retrieve_telemetry(&telemetry_result, elapsed_ms(start));
                result
            }
            Ok(Err(error)) => {
                let telemetry_result = empty_result(RetrieveExitReason::Error);
                emit_retrieve_telemetry(&telemetry_result, elapsed_ms(start));
                Err(MemoryError::Internal(format!(
                    "experience retrieval task failed: {error}"
                )))
            }
            Err(_) => {
                drop(join);
                let reason = if v2 {
                    RetrieveExitReason::TimeoutStage2
                } else {
                    RetrieveExitReason::TimeoutStage1
                };
                let result = empty_result(reason);
                emit_retrieve_telemetry(&result, elapsed_ms(start));
                Ok(result)
            }
        }
    }

    fn retrieve_experiences_inner(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError> {
        let start = Instant::now();
        let v2 = self.is_memory_recall_v2_enabled();
        let timeout_ms = if v2 {
            self.config.timeout_v2_ms
        } else {
            self.config.timeout_v1_ms
        };
        let signature = options
            .as_ref()
            .and_then(|value| value.error_signature.as_deref());
        let preprocessed = preprocess_query(query, signature);
        if preprocessed.filtered_tokens.len() < 2_usize
            || preprocessed.keyword_candidates.is_empty()
        {
            return Ok(empty_result(RetrieveExitReason::EmptyQuery));
        }
        if timed_out(start, timeout_ms) {
            return Ok(empty_result(if v2 {
                RetrieveExitReason::TimeoutStage2
            } else {
                RetrieveExitReason::TimeoutStage1
            }));
        }
        let dir = Path::new(memory_dir);
        if v2 {
            let lexical = index::read_lexical_index(memory_dir)?;
            if timed_out(start, timeout_ms) {
                return Ok(empty_result(RetrieveExitReason::TimeoutStage2));
            }
            if lexical.entries.is_empty() {
                return Ok(empty_result(RetrieveExitReason::EmptyIndex));
            }
            let result = retrieve_v2(dir, &lexical.entries, &lexical, &preprocessed);
            if timed_out(start, timeout_ms) {
                return Ok(empty_result(RetrieveExitReason::TimeoutStage2));
            }
            Ok(result)
        } else {
            let index = index::read_experience_index(memory_dir, self.stats.as_deref())?;
            if timed_out(start, timeout_ms) {
                return Ok(empty_result(RetrieveExitReason::TimeoutStage1));
            }
            if index.entries.is_empty() {
                return Ok(empty_result(RetrieveExitReason::EmptyIndex));
            }
            let result = retrieve_v1(dir, &index.entries, &preprocessed);
            if timed_out(start, timeout_ms) {
                return Ok(empty_result(RetrieveExitReason::TimeoutStage2));
            }
            Ok(result)
        }
    }

    /// Render injection text and emit inject/recall events.
    pub fn inject_experiences(
        &self,
        result: &RetrievalResult,
        memory_dir: &str,
    ) -> Result<String, MemoryError> {
        let v2 = self.is_memory_recall_v2_enabled();
        let text = render_injection(result, v2);
        if !text.trim().is_empty() {
            self.events
                .emit_inject_completed(MemoryExperienceInjectCompletedPayload {
                    injected_count: result.experiences.len(),
                    text_length: text.chars().count(),
                });
            for ranked in &result.experiences {
                self.events.emit_recall(MemoryRecallPayload {
                    memory_dir: memory_dir.to_owned(),
                    filename: ranked.experience.filename.clone(),
                    source: "experience".into(),
                });
            }
        }
        Ok(text)
    }

    /// Detect feedback in user text.
    pub fn detect_feedback(&self, message: &str) -> Option<FeedbackResult> {
        feedback::detect_feedback(message)
    }

    /// Apply feedback to stats and index entries.
    pub fn apply_feedback(
        &self,
        memory_dir: &str,
        hit_paths: Vec<String>,
        mut result: FeedbackResult,
    ) -> Result<FeedbackResult, MemoryError> {
        if hit_paths.is_empty() {
            return Ok(result);
        }

        let dir = Path::new(memory_dir);
        let mut affected = Vec::new();
        index::mutate_index(dir, |index| {
            affected = feedback::apply_to_index(index, &hit_paths, &result);
        })?;
        result.target_files = affected;
        match result.feedback_type {
            FeedbackType::Negative => {
                if let Some(stats) = self.stats.as_ref() {
                    for filename in feedback::hit_filenames(&hit_paths) {
                        if let Err(error) = stats.degrade_memory_stat(
                            memory_dir,
                            &filename,
                            DegradeReason::NegativeFeedback,
                        ) {
                            agent_telemetry::event!(Warn, "memory_experience_degrade_failed");
                            warn!(error = %error.kind(), "memory_experience_degrade_failed");
                        }
                    }
                }
            }
            FeedbackType::Positive => {
                if let Err(error) = feedback::record_positive_feedback_stats(memory_dir, &hit_paths)
                {
                    warn!(error = %error.kind(), "memory_experience_positive_stats_failed");
                }
            }
        }
        self.events
            .emit_feedback_applied(MemoryExperienceFeedbackAppliedPayload {
                feedback_type: result.feedback_type.as_str().to_owned(),
                target_files: result.target_files.len(),
            });
        Ok(result)
    }

    /// Get last hit paths.
    pub fn get_last_experience_hit_paths(&self) -> Result<Vec<String>, MemoryError> {
        Ok(self
            .hit_paths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone())
    }

    /// Set last hit paths.
    pub fn set_last_experience_hit_paths(&self, paths: Vec<String>) -> Result<(), MemoryError> {
        *self
            .hit_paths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = paths;
        Ok(())
    }

    /// Read experience index with self-healing and backfill.
    pub fn read_experience_index(&self, memory_dir: &str) -> Result<ExperienceIndex, MemoryError> {
        index::read_experience_index(memory_dir, self.stats.as_deref())
    }

    /// Read lexical index with self-healing.
    pub fn read_lexical_index(&self, memory_dir: &str) -> Result<LexicalIndex, MemoryError> {
        index::read_lexical_index(memory_dir)
    }

    /// Rebuild V2 index.
    pub fn rebuild_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        index::rebuild_index(memory_dir)
    }

    /// Rebuild legacy index.
    pub fn rebuild_experience_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        index::rebuild_experience_index(memory_dir)
    }

    /// List experiences by index order.
    pub fn list_experiences(
        &self,
        memory_dir: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ExperienceListResult, MemoryError> {
        let index = self.read_experience_index(memory_dir)?;
        let entries = index::sorted_entries(&index);
        let total = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let offset_value = offset.unwrap_or(0_u32);
        let limit_value = limit.map(|value| value.min(500_u32));
        let start = usize::try_from(offset_value).unwrap_or(usize::MAX);
        let files: Vec<ExperienceListItem> = entries
            .into_iter()
            .skip(start)
            .take(
                limit_value
                    .map(|value| value as usize)
                    .unwrap_or(usize::MAX),
            )
            .map(|entry| ExperienceListItem {
                filename: entry.filename.clone(),
                title: entry.title.clone(),
                category: entry.category,
                nature: entry.nature,
                tier: entry.tier,
                quality_score: entry.quality_score,
                low_quality_recall_count: entry.low_quality_recall_count,
                updated_at: entry.updated_at.clone(),
            })
            .collect();
        let has_more = start.saturating_add(files.len()) < entries_total(&index);
        Ok(ExperienceListResult {
            files,
            total,
            offset: offset_value,
            limit: limit_value,
            has_more,
        })
    }

    /// Read one experience file.
    pub fn get_experience(
        &self,
        memory_dir: &str,
        filename: &str,
    ) -> Result<ExperienceFile, MemoryError> {
        let root = Path::new(memory_dir);
        let candidate = resolve_experience_path(root, filename)?;
        if !candidate.is_file() {
            return Err(MemoryError::Io(
                context_management_contracts::memory::IoError {
                    kind: "notfound".into(),
                    message: "experience file not found".into(),
                },
            ));
        }
        let content = fs::read_to_string(&candidate)?;
        let parsed = crate::memory_experience::frontmatter::parse_experience_frontmatter(&content)
            .map_err(MemoryError::Internal)?;
        let title = if parsed.title.is_empty() {
            filename.trim_end_matches(".md").to_owned()
        } else {
            parsed.title
        };
        let frontmatter = ExperienceFrontmatterMeta {
            title,
            description: parsed.description,
            category: parsed
                .category
                .unwrap_or(context_management_contracts::memory::ExperienceCategory::Workflow),
            nature: parsed
                .nature
                .unwrap_or(context_management_contracts::memory::ExperienceNature::Technique),
            tier: parsed
                .tier
                .unwrap_or(context_management_contracts::memory::TierLevel::B),
            quality_score: parsed.quality_score.unwrap_or(0.0_f64),
            keywords: parsed.keywords,
            problem_patterns: parsed.problem_patterns,
            updated_at: parsed
                .updated_at
                .unwrap_or(serde_json::Value::String(String::new())),
        };
        Ok(ExperienceFile {
            filename: filename.to_owned(),
            frontmatter,
            content,
        })
    }

    /// Delete an experience file and remove its index entry.
    pub fn delete_experience(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        let root = Path::new(memory_dir);
        let candidate = resolve_experience_path(root, filename)?;
        if !candidate.is_file() {
            return Err(MemoryError::Io(
                context_management_contracts::memory::IoError {
                    kind: "notfound".into(),
                    message: "experience file not found".into(),
                },
            ));
        }
        fs::remove_file(&candidate)?;
        index::mutate_index(root, |index| {
            index.entries.retain(|entry| entry.filename != filename);
            index.active_count = u32::try_from(index.entries.len()).unwrap_or(u32::MAX);
        })?;
        self.events.emit_delete(MemoryDeletePayload {
            memory_dir: memory_dir.to_owned(),
            filename: filename.to_owned(),
            reason: "delete".into(),
        });
        Ok(())
    }
}

fn timed_out(start: Instant, timeout_ms: u64) -> bool {
    start.elapsed().as_millis() >= u128::from(timeout_ms)
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn empty_result(exit_reason: RetrieveExitReason) -> RetrievalResult {
    RetrievalResult {
        experiences: Vec::new(),
        is_empty: true,
        exit_reason,
        stage1_candidates: 0_usize,
    }
}

fn entries_total(index: &ExperienceIndex) -> usize {
    index.entries.len()
}

fn resolve_experience_path(root: &Path, filename: &str) -> Result<PathBuf, MemoryError> {
    if filename.trim().is_empty() {
        return Err(MemoryError::PathForbidden(
            "empty experience filename".into(),
        ));
    }
    let raw = Path::new(filename);
    if raw.is_absolute()
        || raw.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        })
    {
        return Err(MemoryError::PathForbidden(
            "experience filename must be relative".into(),
        ));
    }
    let candidate = root.join(raw);
    let root_key = std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    let candidate_key = std::fs::canonicalize(&candidate)
        .unwrap_or_else(|_| candidate.clone())
        .to_string_lossy()
        .replace('\\', "/");
    if !candidate_key.starts_with(&root_key) {
        return Err(MemoryError::PathForbidden(
            "experience path escapes memory directory".into(),
        ));
    }
    Ok(candidate)
}

/// Whether `MEMORY_RECALL_V2` is enabled in the current environment.
pub fn is_memory_recall_v2_enabled() -> bool {
    parse_recall_v2_flag(crate::memory_experience::env_access::var("MEMORY_RECALL_V2").as_deref())
}

impl MemoryExperienceApi for MemoryExperience {
    fn retrieve_experiences(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError> {
        self.retrieve_experiences(query, memory_dir, options)
    }
    fn inject_experiences(
        &self,
        result: &RetrievalResult,
        memory_dir: &str,
    ) -> Result<String, MemoryError> {
        self.inject_experiences(result, memory_dir)
    }
    fn detect_feedback(&self, message: &str) -> Result<Option<FeedbackResult>, MemoryError> {
        Ok(self.detect_feedback(message))
    }
    fn apply_feedback(
        &self,
        memory_dir: &str,
        hit_paths: Vec<String>,
        result: FeedbackResult,
    ) -> Result<FeedbackResult, MemoryError> {
        self.apply_feedback(memory_dir, hit_paths, result)
    }
    fn get_last_experience_hit_paths(&self) -> Result<Vec<String>, MemoryError> {
        self.get_last_experience_hit_paths()
    }
    fn set_last_experience_hit_paths(&self, paths: Vec<String>) -> Result<(), MemoryError> {
        self.set_last_experience_hit_paths(paths)
    }
    fn read_experience_index(&self, memory_dir: &str) -> Result<ExperienceIndex, MemoryError> {
        self.read_experience_index(memory_dir)
    }
    fn read_lexical_index(&self, memory_dir: &str) -> Result<LexicalIndex, MemoryError> {
        self.read_lexical_index(memory_dir)
    }
    fn rebuild_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.rebuild_index(memory_dir)
    }
    fn rebuild_experience_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.rebuild_experience_index(memory_dir)
    }
    fn is_memory_recall_v2_enabled(&self) -> bool {
        self.is_memory_recall_v2_enabled()
    }
    fn list_experiences(
        &self,
        memory_dir: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ExperienceListResult, MemoryError> {
        self.list_experiences(memory_dir, limit, offset)
    }
    fn get_experience(
        &self,
        memory_dir: &str,
        filename: &str,
    ) -> Result<ExperienceFile, MemoryError> {
        self.get_experience(memory_dir, filename)
    }
    fn delete_experience(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        self.delete_experience(memory_dir, filename)
    }
}

impl MemoryExperience {
    /// Low-quality penalty ladder helper exposed for tests.
    pub fn penalty_for(count: u32) -> f64 {
        low_quality_penalty(count)
    }

    /// Stage-1 threshold helper exposed for tests.
    pub fn stage1_threshold() -> f64 {
        MIN_STAGE1_SCORE
    }
}
