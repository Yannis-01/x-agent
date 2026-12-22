//! Single L2 crate with separately owned memory management components.
pub mod descriptor;
pub mod event_envelope;
pub mod memory_agents;
pub mod memory_auto_experience;
pub mod memory_auto_workspace;
pub mod memory_dream;
pub mod memory_eliminate;
pub mod memory_experience;
pub mod memory_extraction;
pub mod memory_global;
pub mod memory_index;
pub mod memory_index_fts5;
pub mod memory_migration;
pub mod memory_rules;
pub mod memory_stats;
pub mod memory_workspace;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
