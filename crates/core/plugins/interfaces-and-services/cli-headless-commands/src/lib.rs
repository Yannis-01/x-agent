//! The headless command that sends one prompt and prints the reply.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, HeadlessCommandGroupPlugin, HeadlessHostPlugin, RuntimeCapturePlugin,
};
pub use port::{
    HeadlessBackend, HeadlessOutcome, HeadlessRequest, HeadlessRun, HeadlessService, RuntimeCapture,
};
