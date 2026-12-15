//! The CodeAgent `sessions` command group.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, SessionCommandGroupPlugin, SessionHostPlugin};
pub use port::{
    SessionBackend, SessionDelete, SessionEntry, SessionHost, SessionLease, SessionList,
    SessionOpen, SessionService,
};
