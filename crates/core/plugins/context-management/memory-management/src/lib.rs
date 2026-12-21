//! Single L2 crate with separately owned memory management components.
pub mod descriptor;
pub mod memory_index;
pub mod memory_index_fts5;
pub mod memory_stats;
pub mod memory_workspace;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
