//! Lifecycle and service adapters for this logical plugin.
mod factory;
mod file_system;

pub use factory::{Activation, Factory};
pub use file_system::{FileSystemConfig, FileSystemPlugin};
