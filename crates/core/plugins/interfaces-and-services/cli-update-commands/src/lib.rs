//! The CodeAgent `update` command.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, UpdateCommandGroupPlugin, UpdateHostPlugin};
pub use port::{
    UpdateBackend, UpdateHost, UpdateLease, UpdateOpen, UpdateOutcome, UpdateReport, UpdateRun,
    UpdateService,
};
