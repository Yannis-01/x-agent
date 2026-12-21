//! memory-experience Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_experience::api::MemoryExperienceApi;
use crate::memory::memory_experience::types::{
    ExperienceFile, ExperienceIndex, ExperienceListResult, ExperienceRetrieveOptions,
    FeedbackResult, LexicalIndex, RetrievalResult,
};

/// Cordis slot `codeagent.memory.experience`.
pub struct MemoryExperienceService {
    /// Active implementation.
    pub api: Box<dyn MemoryExperienceApi>,
}

impl MemoryExperienceService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryExperienceApi>) -> Self {
        Self { api }
    }
    /// Retrieve experiences.
    pub fn retrieve_experiences(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError> {
        self.api.retrieve_experiences(query, memory_dir, options)
    }
    /// Inject experiences.
    pub fn inject_experiences(
        &self,
        result: &RetrievalResult,
        memory_dir: &str,
    ) -> Result<String, MemoryError> {
        self.api.inject_experiences(result, memory_dir)
    }
    /// Detect feedback.
    pub fn detect_feedback(&self, message: &str) -> Result<Option<FeedbackResult>, MemoryError> {
        self.api.detect_feedback(message)
    }
    /// Apply feedback.
    pub fn apply_feedback(
        &self,
        memory_dir: &str,
        hit_paths: Vec<String>,
        result: FeedbackResult,
    ) -> Result<FeedbackResult, MemoryError> {
        self.api.apply_feedback(memory_dir, hit_paths, result)
    }
    /// Get last hit paths.
    pub fn get_last_experience_hit_paths(&self) -> Result<Vec<String>, MemoryError> {
        self.api.get_last_experience_hit_paths()
    }
    /// Set last hit paths.
    pub fn set_last_experience_hit_paths(&self, paths: Vec<String>) -> Result<(), MemoryError> {
        self.api.set_last_experience_hit_paths(paths)
    }
    /// Read index.
    pub fn read_experience_index(&self, memory_dir: &str) -> Result<ExperienceIndex, MemoryError> {
        self.api.read_experience_index(memory_dir)
    }
    /// Read lexical index.
    pub fn read_lexical_index(&self, memory_dir: &str) -> Result<LexicalIndex, MemoryError> {
        self.api.read_lexical_index(memory_dir)
    }
    /// Rebuild V2 index.
    pub fn rebuild_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.api.rebuild_index(memory_dir)
    }
    /// Rebuild legacy index.
    pub fn rebuild_experience_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.api.rebuild_experience_index(memory_dir)
    }
    /// V2 flag.
    pub fn is_memory_recall_v2_enabled(&self) -> bool {
        self.api.is_memory_recall_v2_enabled()
    }
    /// List experiences.
    pub fn list_experiences(
        &self,
        memory_dir: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ExperienceListResult, MemoryError> {
        self.api.list_experiences(memory_dir, limit, offset)
    }
    /// Get experience.
    pub fn get_experience(
        &self,
        memory_dir: &str,
        filename: &str,
    ) -> Result<ExperienceFile, MemoryError> {
        self.api.get_experience(memory_dir, filename)
    }
    /// Delete experience.
    pub fn delete_experience(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        self.api.delete_experience(memory_dir, filename)
    }
}

impl Service for MemoryExperienceService {
    const NAME: &'static str = "codeagent.memory.experience";
}
