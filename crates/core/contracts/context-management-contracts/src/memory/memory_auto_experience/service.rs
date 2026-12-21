//! memory-auto-experience Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryTranscriptMessage;
use crate::memory::memory_auto_experience::api::MemoryAutoExperienceApi;
use crate::memory::memory_auto_experience::types::ExperienceExtractionState;

/// Cordis slot `codeagent.memory.auto_experience`.
pub struct MemoryAutoExperienceService {
    pub api: Box<dyn MemoryAutoExperienceApi>,
}

impl MemoryAutoExperienceService {
    pub fn new(api: Box<dyn MemoryAutoExperienceApi>) -> Self {
        Self { api }
    }
    pub fn build_extract_prompt(
        &self,
        memory_dir: &str,
        trajectory: &[MemoryTranscriptMessage],
        existing_experiences: &[String],
    ) -> String {
        self.api
            .build_extract_prompt(memory_dir, trajectory, existing_experiences)
    }
    pub fn state_snapshot(&self, session_id: &str) -> ExperienceExtractionState {
        self.api.state_snapshot(session_id)
    }
    pub fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        self.api.validate_memory_index(memory_dir)
    }
    pub fn extract_written_paths(&self, before: &[String], after: &[String]) -> Vec<String> {
        self.api.extract_written_paths(before, after)
    }
}

impl Service for MemoryAutoExperienceService {
    const NAME: &'static str = "codeagent.memory.auto_experience";
}
