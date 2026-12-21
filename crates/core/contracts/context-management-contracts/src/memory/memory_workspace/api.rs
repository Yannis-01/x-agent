//! memory-workspace business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::{MemoryFileInfo, MemoryScanResult, MemoryToolDecision};
use crate::memory::memory_workspace::types::{MemoryFilesResult, ScanOptions};

/// Workspace memory API.
pub trait MemoryWorkspaceApi: Send + Sync {
    /// List discovered memory files for a request directory.
    fn list_memory_files(
        &self,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError>;
    /// Read one memory file by normalized relative path.
    fn get_memory_file(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError>;
    /// Delete one memory file subject to the delete whitelist.
    fn delete_memory_file(&self, directory: &str, filename: &str) -> Result<(), MemoryError>;
    /// Detect whether a path is managed memory.
    fn is_memory_file(&self, file_path: &str) -> Result<bool, MemoryError>;
    /// Build the memory system-prompt section for a directory.
    fn build_memory_prompt(&self, memory_dir: &str, display_name: &str) -> String;
    /// Scan a memory directory with timeout and status.
    fn scan_memory_files(
        &self,
        memory_dir: &str,
        options: &ScanOptions,
    ) -> Result<MemoryScanResult, MemoryError>;
    /// Resolve the auto-memory directory for a request directory.
    fn resolve_memory_dir(&self, directory: &str) -> Result<String, MemoryError>;
    /// Evaluate the model memory write tool gate.
    fn can_use_tool(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        auto_mem_dir: &str,
    ) -> MemoryToolDecision;
}
