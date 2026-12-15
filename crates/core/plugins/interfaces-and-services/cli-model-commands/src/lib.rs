//! The CodeAgent `models` command.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, ModelCommandGroupPlugin, ModelHostPlugin};
pub use port::{ModelBackend, ModelHost, ModelLease, ModelList, ModelOpen, ModelProvider, ModelService};
