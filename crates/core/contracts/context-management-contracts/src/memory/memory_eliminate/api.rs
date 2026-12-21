//! memory-eliminate business traits.

use core_contracts::CancellationToken;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_eliminate::types::{EnforceLimitResult, EvictionConfig, EvictionResult};

/// Elimination API.
pub trait MemoryEliminateApi: Send + Sync {
    /// Synchronous pre-extraction memory limit enforcement.
    fn enforce_memory_limit(
        &self,
        memory_dir: &str,
        signal: CancellationToken,
    ) -> Result<EnforceLimitResult, MemoryError>;
    /// Evict memory files under the given or current configuration.
    fn evict_memories(
        &self,
        memory_dir: &str,
        config: Option<EvictionConfig>,
    ) -> Result<EvictionResult, MemoryError>;
    /// Fire-and-forget automatic eviction trigger.
    fn trigger_auto_eviction(&self, memory_dir: &str);
    /// Count memory files in the directory (single pass).
    fn observe_directory(&self, memory_dir: &str) -> Result<u32, MemoryError>;
    /// Current eviction configuration snapshot.
    fn eviction_config(&self) -> EvictionConfig;
    /// Update the cached eviction configuration snapshot.
    fn update_eviction_config(&self, config: EvictionConfig);
}
