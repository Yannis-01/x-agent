//! Core 的基础存储插件。
#![warn(missing_docs)]

mod config;
mod db;
mod descriptor;
mod file;
mod jsonl;
mod plugin;
mod resource;
#[cfg(test)]
#[path = "../tests/unit/resource/limits.rs"]
mod resource_limits;

pub use config::{SqliteJournalMode, StorageConfig};
pub use db::LocalSqliteBackend;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use file::LocalFileBackend;
pub use jsonl::LocalJsonlBackend;
pub use plugin::{Activation, Factory, StoragePlugin};
