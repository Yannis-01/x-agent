//! Built-in filesystem primitives: the `codeagent.fs` provider and its access
//! policy, built on the single Cordis runtime.
mod descriptor;
mod file_system;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, FileAccessPolicyConfig, FileAccessPolicyPlugin, FileSystemConfig,
    FileSystemPlugin, ReadStateConfig,
};
