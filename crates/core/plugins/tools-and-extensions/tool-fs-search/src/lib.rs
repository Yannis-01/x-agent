//! `tool_fs_search` L2 plugin.

mod descriptor;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::Factory;
