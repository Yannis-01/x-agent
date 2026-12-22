//! Rule memory plugin.
//!
//! Discovers `.cac/rules/*.md` files, parses conditional path globs and owns
//! metadata-preserving merge helpers for later consolidation.

pub(crate) mod compat;
pub(crate) mod config;
pub(crate) mod frontmatter;
pub(crate) mod glob;
pub(crate) mod rules;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_rules::MemoryRulesPlugin;
pub use crate::plugin::{Activation, Factory};
pub use compat::match_compat_conditional_rules;
pub use config::MemoryRulesConfig;
pub use frontmatter::{
    ParsedRuleFrontmatter, merge_preserving_metadata, parse_frontmatter, processed_content,
};
pub use glob::match_glob;
pub use rules::MemoryRules;
