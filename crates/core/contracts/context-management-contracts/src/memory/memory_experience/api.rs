//! memory-experience business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::memory_experience::types::{
    ExperienceFile, ExperienceIndex, ExperienceListResult, ExperienceRetrieveOptions,
    FeedbackResult, LexicalIndex, RetrievalResult,
};

/// Experience memory API.
pub trait MemoryExperienceApi: Send + Sync {
    /// Retrieve relevant experiences using V1/V2 dispatch.
    fn retrieve_experiences(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError>;
    /// Render retrieval result as injection text and emit inject event.
    fn inject_experiences(
        &self,
        result: &RetrievalResult,
        memory_dir: &str,
    ) -> Result<String, MemoryError>;
    /// Detect feedback in a user message.
    fn detect_feedback(&self, message: &str) -> Result<Option<FeedbackResult>, MemoryError>;
    /// Apply feedback to index and stats.
    fn apply_feedback(
        &self,
        memory_dir: &str,
        hit_paths: Vec<String>,
        result: FeedbackResult,
    ) -> Result<FeedbackResult, MemoryError>;
    /// Last hit paths.
    fn get_last_experience_hit_paths(&self) -> Result<Vec<String>, MemoryError>;
    /// Set last hit paths.
    fn set_last_experience_hit_paths(&self, paths: Vec<String>) -> Result<(), MemoryError>;
    /// Read experience index.
    fn read_experience_index(&self, memory_dir: &str) -> Result<ExperienceIndex, MemoryError>;
    /// Read lexical index.
    fn read_lexical_index(&self, memory_dir: &str) -> Result<LexicalIndex, MemoryError>;
    /// Full V2 rebuild.
    fn rebuild_index(&self, memory_dir: &str) -> Result<(), MemoryError>;
    /// Legacy rebuild.
    fn rebuild_experience_index(&self, memory_dir: &str) -> Result<(), MemoryError>;
    /// V2 flag.
    fn is_memory_recall_v2_enabled(&self) -> bool;
    /// List experiences.
    fn list_experiences(
        &self,
        memory_dir: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ExperienceListResult, MemoryError>;
    /// Read one experience.
    fn get_experience(
        &self,
        memory_dir: &str,
        filename: &str,
    ) -> Result<ExperienceFile, MemoryError>;
    /// Delete one experience.
    fn delete_experience(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError>;
}
