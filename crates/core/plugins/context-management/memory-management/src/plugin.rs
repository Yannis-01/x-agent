//! Lifecycle and factory adapters shared by memory management components.
mod factory;
pub use factory::{Activation, Factory};
pub mod memory_index;
pub mod memory_index_fts5;
pub mod memory_stats;
pub mod memory_workspace;
