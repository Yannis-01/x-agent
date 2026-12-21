//! Lifecycle and factory adapters shared by memory management components.
mod factory;
pub use factory::{Activation, Factory};
pub mod memory_agents;
pub mod memory_auto_experience;
pub mod memory_auto_workspace;
pub mod memory_dream;
pub mod memory_eliminate;
pub mod memory_experience;
pub(crate) mod memory_extraction;
pub mod memory_global;
pub mod memory_index;
pub mod memory_index_fts5;
pub mod memory_migration;
pub mod memory_rules;
pub mod memory_stats;
pub mod memory_workspace;
