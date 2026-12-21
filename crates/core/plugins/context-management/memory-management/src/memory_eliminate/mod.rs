//! Memory elimination plugin.
//!
//! Directory count self-checks, tiered background eviction, synchronous
//! pre-extraction limit enforcement and `memory-management/memory.delete` event emission.

pub(crate) mod config;
pub(crate) mod env_access;
pub(crate) mod eviction;
pub(crate) mod scan;
pub(crate) mod telemetry;

use std::sync::{Arc, RwLock};

use context_management_contracts::{
    CancellationToken,
    memory::{
        EnforceLimitResult, EvictionConfig, EvictionResult, MemoryDeletePayload,
        MemoryEliminateApi, MemoryError, MemoryStats, MemoryStatsService,
    },
};

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_eliminate::MemoryEliminatePlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::{
    default_memory_dir, is_auto_memory_enabled, is_remote_without_memory_base,
    parse_eviction_config, read_auto_memory_setting, read_eviction_config,
};
pub use eviction::{
    DAY_MS, classify_eviction, enforce_memory_limit_with_stats, evict_memories_with_stats,
    select_tier_candidates,
};
pub use scan::{MemoryFileInfo, count_memory_files, is_memory_file_relative, scan_memory_files};
pub use telemetry::dir_hash;

/// Event emission port for memory elimination.
pub trait MemoryEliminateEventEmitter: Send + Sync {
    /// Emit `memory-management/memory.delete`.
    fn emit_delete(&self, payload: MemoryDeletePayload);
}

/// No-op emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMemoryEliminateEventEmitter;

impl MemoryEliminateEventEmitter for NoopMemoryEliminateEventEmitter {
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

/// Background task spawner port.
pub trait EvictionSpawner: Send + Sync {
    /// Run one fire-and-forget eviction closure.
    fn spawn(&self, task: Box<dyn FnOnce() + Send + 'static>);
}

/// Inline spawner (tests / deterministic execution).
#[derive(Debug, Clone, Copy, Default)]
pub struct InlineSpawner;

impl EvictionSpawner for InlineSpawner {
    fn spawn(&self, task: Box<dyn FnOnce() + Send + 'static>) {
        task();
    }
}

/// Tokio blocking spawner used by production.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioSpawner;

impl EvictionSpawner for TokioSpawner {
    fn spawn(&self, task: Box<dyn FnOnce() + Send + 'static>) {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(task);
            }
            Err(_) => task(),
        }
    }
}

/// Memory elimination service implementation.
#[derive(Clone)]
pub struct MemoryEliminate {
    config: Arc<RwLock<EvictionConfig>>,
    stats: Option<Arc<MemoryStatsService>>,
    events: Arc<dyn MemoryEliminateEventEmitter>,
    spawner: Arc<dyn EvictionSpawner>,
}

impl MemoryEliminate {
    /// Create a service with configuration, optional stats and event emitter.
    pub fn new(
        config: EvictionConfig,
        stats: Option<Arc<MemoryStatsService>>,
        events: Arc<dyn MemoryEliminateEventEmitter>,
    ) -> Self {
        Self {
            config: Arc::new(RwLock::new(config.sanitized())),
            stats,
            events,
            spawner: Arc::new(TokioSpawner),
        }
    }

    /// Override the task spawner (tests).
    pub fn with_spawner(mut self, spawner: Arc<dyn EvictionSpawner>) -> Self {
        self.spawner = spawner;
        self
    }

    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            .unwrap_or(0_i64)
    }

    fn stats_map(&self, memory_dir: &str) -> MemoryStats {
        self.stats
            .as_ref()
            .and_then(|stats| stats.read_memory_stats(memory_dir).ok())
            .unwrap_or_default()
    }

    fn run_auto_eviction(&self, memory_dir: &str) {
        let config = self.eviction_config();
        let count = match scan_memory_files(memory_dir) {
            Ok(files) => u32::try_from(files.len()).unwrap_or(u32::MAX),
            Err(_) => return,
        };
        telemetry::emit_dir_counts(memory_dir, count, "auto_memory");
        if i32::try_from(count).unwrap_or(i32::MAX) <= config.max_files {
            return;
        }
        let operation_id = uuid::Uuid::new_v4().to_string();
        telemetry::emit_eviction_triggered(
            &operation_id,
            count,
            config.max_files,
            "auto_eviction",
            &config,
        );
        let stats = self.stats_map(memory_dir);
        let now = self.now_ms();
        if let Err(error) = eviction::evict_memories_with_stats_operation(
            memory_dir,
            config,
            &stats,
            now,
            self.events.as_ref(),
            "auto_eviction",
            &operation_id,
        ) {
            telemetry::emit_eviction_failed(&operation_id, error.kind());
        }
    }
}

impl MemoryEliminateApi for MemoryEliminate {
    fn enforce_memory_limit(
        &self,
        memory_dir: &str,
        signal: CancellationToken,
    ) -> Result<EnforceLimitResult, MemoryError> {
        let config = self.eviction_config();
        let stats = self.stats_map(memory_dir);
        eviction::enforce_memory_limit_with_stats(
            memory_dir,
            &signal,
            config,
            &stats,
            self.now_ms(),
            self.events.as_ref(),
        )
    }

    fn evict_memories(
        &self,
        memory_dir: &str,
        config: Option<EvictionConfig>,
    ) -> Result<EvictionResult, MemoryError> {
        let config = config.unwrap_or_else(|| self.eviction_config()).sanitized();
        let stats = self.stats_map(memory_dir);
        eviction::evict_memories_with_stats(
            memory_dir,
            config,
            &stats,
            self.now_ms(),
            self.events.as_ref(),
            "auto_eviction",
        )
    }

    fn trigger_auto_eviction(&self, memory_dir: &str) {
        let clone = self.clone();
        let directory = memory_dir.to_owned();
        self.spawner
            .spawn(Box::new(move || clone.run_auto_eviction(&directory)));
    }

    fn observe_directory(&self, memory_dir: &str) -> Result<u32, MemoryError> {
        let count = scan::count_memory_files(memory_dir)?;
        telemetry::emit_dir_counts(memory_dir, count, "auto_memory");
        Ok(count)
    }

    fn eviction_config(&self) -> EvictionConfig {
        self.config.read().map(|guard| *guard).unwrap_or_default()
    }

    fn update_eviction_config(&self, config: EvictionConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config.sanitized();
        }
    }
}
