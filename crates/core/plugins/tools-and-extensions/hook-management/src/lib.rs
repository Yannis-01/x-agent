//! EL-K08: declarative hooks. The core dispatcher owns ecosystem order and final decisions.
pub mod callback;
pub mod capabilities;
mod codec;
pub mod command;
mod config;
mod descriptor;
mod environment;
mod exec;
pub mod hooks;
mod http;
mod lifecycle;
mod merge;
mod plugin;
pub mod source;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, CodeAgentHooksConfig, CodeAgentHooksPlugin, Factory, HTTP_ROUTES};

mod env_access;
