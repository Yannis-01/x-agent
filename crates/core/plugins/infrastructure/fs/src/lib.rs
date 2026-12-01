//! Built-in filesystem primitives: the `codeagent.fs` provider, its access policy
//! and its observation policy, built on the single Cordis runtime.
mod descriptor;
mod file_system;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, FileAccessPolicyConfig, FileAccessPolicyPlugin, FileSystemConfig,
    FileSystemPlugin, FsObservationPolicyConfig, FsObservationPolicyPlugin,
};
