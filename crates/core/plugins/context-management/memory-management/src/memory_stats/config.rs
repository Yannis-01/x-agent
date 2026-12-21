//! Plugin configuration for memory statistics.

use std::time::Duration;

/// Default buffered flush interval (30 seconds).
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(30_000);

/// Startup configuration for the memory statistics plugin.
#[derive(Debug, Clone)]
pub struct MemoryStatsConfig {
    /// Interval between periodic buffer flushes.
    pub flush_interval: Duration,
}

impl Default for MemoryStatsConfig {
    fn default() -> Self {
        Self {
            flush_interval: DEFAULT_FLUSH_INTERVAL,
        }
    }
}
