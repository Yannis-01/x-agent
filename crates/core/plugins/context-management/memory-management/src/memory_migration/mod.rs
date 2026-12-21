//! ContextFS to legacy memory migration plugin.

pub(crate) mod config;
pub(crate) mod migration;
pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_migration::MemoryMigrationPlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::MemoryMigrationConfig;
pub use migration::{
    MemoryMigration, REVERSE_TYPE_MAP, generate_legacy_description, migrate_contextfs_to_legacy,
};
