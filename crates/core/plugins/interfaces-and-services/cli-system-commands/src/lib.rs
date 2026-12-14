//! The CodeAgent `generate` command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, GenerateCommandGroupPlugin};
