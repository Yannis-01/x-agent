//! File-backed skill catalogue plugin.
//!
//! This first delivery covers discovery, list/detail, enable/disable and
//! prompt rendering. Search, watching, market installation and model tooling
//! are intentionally separate follow-ups.

mod catalog;
mod plugin;
mod slash;

pub use catalog::{FileSystemSkillProvider, SkillCatalog, SkillConfig};
pub use plugin::SkillPlugin;
pub use slash::SkillSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
