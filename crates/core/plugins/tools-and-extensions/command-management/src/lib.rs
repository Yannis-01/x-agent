//! File-backed prompt command catalogue plugin.
//!
//! Delivery scope: discovery, list/detail and prompt rendering. Namespace
//! mapping, enable/disable, market installation, hooks and watching are
//! follow-ups; commands are always enabled in this first version.

mod catalog;
mod plugin;
mod slash;

pub use catalog::{CommandCatalog, CommandConfig, FileSystemCommandProvider};
pub use plugin::CommandPlugin;
pub use slash::CommandSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
