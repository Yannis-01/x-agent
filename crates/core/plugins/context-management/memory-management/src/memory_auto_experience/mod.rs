//! Auto experience memory plugin.
//!
//! Independent turn-end experience extraction, per-session coalescing state
//! machine, three-step extraction prompt, fork execution and index maintenance.

pub(crate) mod config;
pub(crate) mod coordinator;
pub(crate) mod env_access;
pub(crate) mod paths;
pub(crate) mod prompt;
pub(crate) mod state;
pub(crate) mod telemetry;
pub(crate) mod tracker;

use context_management_contracts::memory::{
    ExperienceExtractionState, MemoryAutoExperienceApi, MemoryError, MemoryTranscriptMessage,
};

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_auto_experience::MemoryAutoExperiencePlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::{AutoExperienceConfig, apply_env_overrides, read_auto_experience_config};
pub use context_management_contracts::memory::{MAX_EXPERIENCES_PER_SESSION, MAX_TRAILING_RUNS};
pub use coordinator::{
    DEFAULT_MAX_TRAILING_RUNS, ExperienceExecutor, ExperienceExtractionOutcome,
    ExperienceExtractionRequest, ExperienceIndexMaintainer, ExperienceRunOutcome,
    ExperienceRunRequest, ExperienceSystemMessageEmitter, MemoryAutoExperience, MemoryWriteEmitter,
    NoopExperienceExecutor, NoopExperienceIndexMaintainer, NoopExperienceSystemMessageEmitter,
    NoopMemoryWriteEmitter,
};
pub use paths::derive_memory_dir;
pub use prompt::{
    build_experience_extract_prompt, experience_system_prompt, extract_written_paths,
    is_experience_file, read_existing_experiences, sanitize_written_paths,
    snapshot_experience_files, validate_memory_index,
};
pub use state::{begin_or_coalesce, finish_and_next};
pub use telemetry::{
    ExperienceExtractCompleteTelemetry, ExperienceExtractErrorTelemetry, emit_extract_complete,
    emit_extract_error, extract_complete_telemetry, extract_error_telemetry,
};

impl MemoryAutoExperienceApi for MemoryAutoExperience {
    fn build_extract_prompt(
        &self,
        memory_dir: &str,
        trajectory: &[MemoryTranscriptMessage],
        existing_experiences: &[String],
    ) -> String {
        build_experience_extract_prompt(memory_dir, trajectory, existing_experiences)
    }
    fn state_snapshot(&self, session_id: &str) -> ExperienceExtractionState {
        MemoryAutoExperience::state_snapshot(self, session_id)
    }
    fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        validate_memory_index(memory_dir)
    }
    fn extract_written_paths(&self, before: &[String], after: &[String]) -> Vec<String> {
        extract_written_paths(before, after)
    }
}
