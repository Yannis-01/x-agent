//! memory-migration business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::memory_migration::types::MigrationReport;

/// Migration API.
pub trait MemoryMigrationApi: Send + Sync {
    /// Migrate ContextFS memories to legacy files.
    fn migrate_contextfs_to_legacy(
        &self,
        memory_dir: &str,
        dry_run: bool,
    ) -> Result<MigrationReport, MemoryError>;
    /// Preview migration without writes.
    fn dry_run_contextfs_to_legacy(&self, memory_dir: &str)
    -> Result<MigrationReport, MemoryError>;
    /// Whether the memory directory is already migrated.
    fn is_migrated(&self, memory_dir: &str) -> bool;
}
