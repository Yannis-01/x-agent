//! The CodeAgent `skills` command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, SkillCommandGroupPlugin, SkillHostPlugin};
pub use port::{SkillBackend, SkillLease, SkillOpen, SkillService};
