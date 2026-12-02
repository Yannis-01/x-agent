//! The CodeAgent version and help command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, FlagCommandGroupPlugin, FlagGroupConfig, PUBLIC_COMMAND_IDS,
};
