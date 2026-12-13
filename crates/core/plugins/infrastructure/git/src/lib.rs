//! Infrastructure L2 plugin implementing `codeagent.git` (`GitService`).

mod descriptor;
mod diff;
mod exec;
pub mod plugin;
mod repo;
mod watcher;
mod worktree;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, GitPlugin, GitPluginConfig};

mod env_access;
