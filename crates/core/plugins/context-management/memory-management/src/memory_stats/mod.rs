//! Shared memory recall statistics.
//!
//! The store owns per-directory recall buffers, the 30s flush loop and the
//! `_recallStats.json` file lock used by degradation and cleanup operations.

pub(crate) mod config;
pub(crate) mod store;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_stats::MemoryStatsPlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::{DEFAULT_FLUSH_INTERVAL, MemoryStatsConfig};
pub use store::{
    MemoryStatsStore, cleanup_orphaned_stats, compute_recall_shape, degrade_memory_stat,
    log_memory_recall_shape, merge_archived_stats, read_memory_stats, remove_memory_stat,
    write_memory_stats,
};
