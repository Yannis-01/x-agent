//! The CodeAgent version and help command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, FlagCommandGroupPlugin, FlagGroupConfig, HealthCheckHostPlugin,
    PUBLIC_COMMAND_IDS,
};

mod port;
pub use port::{HealthCheckBackend, HealthCheckRun, HealthCheckService};
