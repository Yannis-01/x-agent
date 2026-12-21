//! memory-auto-experience business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryTranscriptMessage;
use crate::memory::memory_auto_experience::types::ExperienceExtractionState;

/// Auto experience API.
pub trait MemoryAutoExperienceApi: Send + Sync {
    /// Build the three-step experience extraction prompt.
    fn build_extract_prompt(
        &self,
        memory_dir: &str,
        trajectory: &[MemoryTranscriptMessage],
        existing_experiences: &[String],
    ) -> String;
    /// State snapshot for one session.
    fn state_snapshot(&self, session_id: &str) -> ExperienceExtractionState;
    /// Clean dangling MEMORY.md pointers.
    fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError>;
    /// Find newly written files between two snapshots.
    fn extract_written_paths(&self, before: &[String], after: &[String]) -> Vec<String>;
}
