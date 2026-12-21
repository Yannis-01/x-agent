//! memory-workspace Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::{MemoryFileInfo, MemoryScanResult, MemoryToolDecision};
use crate::memory::memory_workspace::api::MemoryWorkspaceApi;
use crate::memory::memory_workspace::types::{MemoryFilesResult, ScanOptions};

/// Cordis slot `codeagent.memory.workspace`.
pub struct MemoryWorkspaceService {
    /// Active workspace implementation.
    pub api: Box<dyn MemoryWorkspaceApi>,
}

impl MemoryWorkspaceService {
    /// Wrap a workspace implementation.
    pub fn new(api: Box<dyn MemoryWorkspaceApi>) -> Self {
        Self { api }
    }

    /// List discovered memory files.
    pub fn list_memory_files(
        &self,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError> {
        self.api.list_memory_files(directory, limit, offset)
    }

    /// Read one memory file.
    pub fn get_memory_file(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.api.get_memory_file(directory, filename)
    }

    /// Delete one memory file.
    pub fn delete_memory_file(&self, directory: &str, filename: &str) -> Result<(), MemoryError> {
        self.api.delete_memory_file(directory, filename)
    }

    /// Detect managed memory paths.
    pub fn is_memory_file(&self, file_path: &str) -> Result<bool, MemoryError> {
        self.api.is_memory_file(file_path)
    }

    /// Build the memory prompt section.
    pub fn build_memory_prompt(&self, memory_dir: &str, display_name: &str) -> String {
        self.api.build_memory_prompt(memory_dir, display_name)
    }

    /// Scan a memory directory with timeout and status.
    pub fn scan_memory_files(
        &self,
        memory_dir: &str,
        options: &ScanOptions,
    ) -> Result<MemoryScanResult, MemoryError> {
        self.api.scan_memory_files(memory_dir, options)
    }

    /// Resolve the auto-memory directory for a request directory.
    pub fn resolve_memory_dir(&self, directory: &str) -> Result<String, MemoryError> {
        self.api.resolve_memory_dir(directory)
    }

    /// Evaluate the model memory write tool gate.
    pub fn can_use_tool(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        auto_mem_dir: &str,
    ) -> MemoryToolDecision {
        self.api.can_use_tool(tool_name, input, auto_mem_dir)
    }
}

impl Service for MemoryWorkspaceService {
    const NAME: &'static str = "codeagent.memory.workspace";
}
