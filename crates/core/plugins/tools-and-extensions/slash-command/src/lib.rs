//! Slash-command registry plugin.
//!
//! This plugin is an abstraction layer only: it publishes the registry and
//! dispatch service and never hardcodes a command. Feature plugins register
//! their own commands during `apply`; TUI/HTTP adapters dispatch through the
//! same service.

mod plugin;
mod registry;

pub use plugin::SlashCommandPlugin;
pub use registry::SlashCommandRegistry;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
