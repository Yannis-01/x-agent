//! Built-in local filesystem primitives published as `codeagent.fs`.
mod descriptor;
mod file_system;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, FileSystemConfig, FileSystemPlugin};
