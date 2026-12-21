//! Global user-level memory plugin.
//!
//! Discovers managed and user `AGENTS.md` and rules files, builds the
//! `agents_md` system-prompt section and owns managed-path protection.

pub(crate) mod config;
pub(crate) mod discover;
pub(crate) mod env_access;
pub(crate) mod frontmatter;
pub(crate) mod global;
pub(crate) mod settings;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_global::MemoryGlobalPlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::MemoryGlobalConfig;
pub use discover::normalize_path;
pub use frontmatter::{ParsedGlobalFrontmatter, parse_frontmatter, processed_content};
pub use global::{
    AGENTS_MD_SECTION_NAME, AGENTS_MD_SECTION_PRIORITY, MemoryGlobal, is_managed_memory_path,
};
pub use settings::read_user_settings;
