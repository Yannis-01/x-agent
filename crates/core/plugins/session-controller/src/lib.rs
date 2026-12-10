//! Session input, abort and status endpoints served by a Cordis plugin on top of the Agent Runtime.
mod api;
mod descriptor;
mod event;
mod instance_dispose;
mod plugin;

pub use api::MAX_PROMPT_BYTES;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use event::SessionStatusEvent;
pub use plugin::{Activation, Factory, SessionControllerPlugin};
