//! memory-eliminate Cordis service slot.

use cordis_rs::Service;
use core_contracts::CancellationToken;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_eliminate::api::MemoryEliminateApi;
use crate::memory::memory_eliminate::types::{EnforceLimitResult, EvictionConfig, EvictionResult};

/// Cordis slot `codeagent.memory.eliminate`.
pub struct MemoryEliminateService {
    pub api: Box<dyn MemoryEliminateApi>,
}

impl MemoryEliminateService {
    pub fn new(api: Box<dyn MemoryEliminateApi>) -> Self {
        Self { api }
    }
    pub fn enforce_memory_limit(
        &self,
        memory_dir: &str,
        signal: CancellationToken,
    ) -> Result<EnforceLimitResult, MemoryError> {
        self.api.enforce_memory_limit(memory_dir, signal)
    }
    pub fn evict_memories(
        &self,
        memory_dir: &str,
        config: Option<EvictionConfig>,
    ) -> Result<EvictionResult, MemoryError> {
        self.api.evict_memories(memory_dir, config)
    }
    pub fn trigger_auto_eviction(&self, memory_dir: &str) {
        self.api.trigger_auto_eviction(memory_dir)
    }
    pub fn observe_directory(&self, memory_dir: &str) -> Result<u32, MemoryError> {
        self.api.observe_directory(memory_dir)
    }
    pub fn eviction_config(&self) -> EvictionConfig {
        self.api.eviction_config()
    }
    pub fn update_eviction_config(&self, config: EvictionConfig) {
        self.api.update_eviction_config(config)
    }
}

impl Service for MemoryEliminateService {
    const NAME: &'static str = "codeagent.memory.eliminate";
}
