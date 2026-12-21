//! Cordis service slots and domain traits for memory plugins.

use std::{collections::HashSet, sync::Arc};

use cordis_rs::Service;

use super::{
    DegradeReason, FindRelevantMemoriesOptions, MemoryError, MemoryFileInfo, MemoryFilesResult,
    MemoryScanResult, MemoryStats, MemoryToolDecision, RelevantMemory, ScanOptions,
};

/// Contract for a searchable memory index implementation.
pub trait MemoryIndex: Send + Sync {
    /// Find up to five relevant memories for a query.
    fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError>;
}

/// Registry API exposed by the `memory-index` contract service.
pub trait MemoryIndexApi: Send + Sync {
    /// Register the active index implementation.
    fn register_index(&self, index: Arc<dyn MemoryIndex>) -> Result<(), MemoryError>;
    /// Remove the active index implementation when it matches `index`.
    fn unregister_index(&self, index: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError>;
    /// Dispatch a query to the active implementation, or return empty when absent.
    fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError>;
}

/// Cordis slot `codeagent.memory.index`.
pub struct MemoryIndexService {
    /// Active registry implementation.
    pub api: Box<dyn MemoryIndexApi>,
}

impl MemoryIndexService {
    /// Wrap a registry implementation.
    pub fn new(api: Box<dyn MemoryIndexApi>) -> Self {
        Self { api }
    }

    /// Register the active index implementation.
    pub fn register_index(&self, index: Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        self.api.register_index(index)
    }

    /// Remove the active index implementation when it matches `index`.
    pub fn unregister_index(&self, index: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        self.api.unregister_index(index)
    }

    /// Dispatch a relevant-memory query.
    pub fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        self.api.find_relevant(query, memory_dir, opts)
    }
}

impl Service for MemoryIndexService {
    const NAME: &'static str = "codeagent.memory.index";
}

/// Register an implementation through the contract service.
pub fn register_index(
    service: &MemoryIndexService,
    index: Arc<dyn MemoryIndex>,
) -> Result<(), MemoryError> {
    service.register_index(index)
}

/// Public statistics API.
pub trait MemoryStatsApi: Send + Sync {
    /// Apply negative feedback degradation and persist immediately.
    fn degrade_memory_stat(
        &self,
        memory_dir: &str,
        filename: &str,
        reason: DegradeReason,
    ) -> Result<(), MemoryError>;
    /// Read per-file statistics.
    fn read_memory_stats(&self, memory_dir: &str) -> Result<MemoryStats, MemoryError>;
    /// Remove a file's statistics.
    fn remove_memory_stat(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError>;
    /// Remove orphan statistics not present in `existing_filenames`.
    fn cleanup_orphaned_stats(
        &self,
        memory_dir: &str,
        existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError>;
    /// Merge archived statistics back into main entries.
    fn merge_archived_stats(&self, memory_dir: &str) -> Result<usize, MemoryError>;
    /// Flush all buffered recall counts.
    fn flush_all_buffers(&self) -> Result<(), MemoryError>;
    /// Compute recall-shape telemetry for a directory.
    fn log_memory_recall_shape(&self, memory_dir: &str) -> super::RecallShape;
}

/// Cordis slot `codeagent.memory.stats`.
pub struct MemoryStatsService {
    /// Active statistics implementation.
    pub api: Box<dyn MemoryStatsApi>,
}

impl MemoryStatsService {
    /// Wrap a statistics implementation.
    pub fn new(api: Box<dyn MemoryStatsApi>) -> Self {
        Self { api }
    }

    /// Apply negative feedback degradation.
    pub fn degrade_memory_stat(
        &self,
        memory_dir: &str,
        filename: &str,
        reason: DegradeReason,
    ) -> Result<(), MemoryError> {
        self.api.degrade_memory_stat(memory_dir, filename, reason)
    }

    /// Read per-file statistics.
    pub fn read_memory_stats(&self, memory_dir: &str) -> Result<MemoryStats, MemoryError> {
        self.api.read_memory_stats(memory_dir)
    }

    /// Remove a file's statistics.
    pub fn remove_memory_stat(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        self.api.remove_memory_stat(memory_dir, filename)
    }

    /// Remove orphan statistics not present in `existing_filenames`.
    pub fn cleanup_orphaned_stats(
        &self,
        memory_dir: &str,
        existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError> {
        self.api
            .cleanup_orphaned_stats(memory_dir, existing_filenames)
    }

    /// Merge archived statistics back into main entries.
    pub fn merge_archived_stats(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        self.api.merge_archived_stats(memory_dir)
    }

    /// Flush all buffered counts.
    pub fn flush_all_buffers(&self) -> Result<(), MemoryError> {
        self.api.flush_all_buffers()
    }

    /// Compute recall-shape telemetry for a directory.
    pub fn log_memory_recall_shape(&self, memory_dir: &str) -> super::RecallShape {
        self.api.log_memory_recall_shape(memory_dir)
    }
}

impl Service for MemoryStatsService {
    const NAME: &'static str = "codeagent.memory.stats";
}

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
