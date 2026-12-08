//! The headless command that sends one prompt and prints the reply.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;
pub mod runtime;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, HeadlessCommandGroupPlugin, HeadlessHostPlugin, SharedHeadlessPlugin,
};
pub use port::{
    ExecutionMode, HeadlessAccepted, HeadlessBackend, HeadlessOutcome, HeadlessRequest,
    HeadlessRun, HeadlessService, PermissionMode,
};
