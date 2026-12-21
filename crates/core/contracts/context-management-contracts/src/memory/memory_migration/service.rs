//! memory-migration Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_migration::api::MemoryMigrationApi;
use crate::memory::memory_migration::types::MigrationReport;

/// Cordis slot `codeagent.memory.migration`.
pub struct MemoryMigrationService {
    /// Active implementation.
    pub api: Box<dyn MemoryMigrationApi>,
}

impl MemoryMigrationService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryMigrationApi>) -> Self {
        Self { api }
    }
    /// Migrate.
    pub fn migrate_contextfs_to_legacy(
        &self,
        memory_dir: &str,
        dry_run: bool,
    ) -> Result<MigrationReport, MemoryError> {
        self.api.migrate_contextfs_to_legacy(memory_dir, dry_run)
    }
    /// Dry run.
    pub fn dry_run_contextfs_to_legacy(
        &self,
        memory_dir: &str,
    ) -> Result<MigrationReport, MemoryError> {
        self.api.dry_run_contextfs_to_legacy(memory_dir)
    }
    /// Whether migrated.
    pub fn is_migrated(&self, memory_dir: &str) -> bool {
        self.api.is_migrated(memory_dir)
    }
}

impl Service for MemoryMigrationService {
    const NAME: &'static str = "codeagent.memory.migration";
}
