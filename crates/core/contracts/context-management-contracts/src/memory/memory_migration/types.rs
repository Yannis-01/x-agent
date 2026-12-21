//! memory-migration mapping, error and report types.

use serde::{Deserialize, Serialize};

/// Migration error entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationError {
    /// Source path.
    pub path: String,
    /// Error detail (truncated to 200 chars).
    pub error: String,
}

/// Migration mapping detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationMapping {
    /// Source directory path.
    pub source_path: String,
    /// Target file path.
    pub target_path: String,
    /// Source memory type.
    pub memory_type: String,
    /// Legacy frontmatter type.
    pub legacy_type: String,
    /// Title.
    pub title: String,
}

/// Migration report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    /// Successfully migrated entries.
    pub migrated_count: u32,
    /// Skipped entries.
    pub skipped_count: u32,
    /// Per-entry errors.
    pub errors: Vec<MigrationError>,
    /// Mappings.
    pub mappings: Vec<MigrationMapping>,
}
