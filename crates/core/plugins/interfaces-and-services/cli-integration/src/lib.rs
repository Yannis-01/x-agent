//! CLI command classification; execution and process assembly remain in bootstrap.
mod plugin;
pub use plugin::{CliIntegrationPlugin, classify};

pub mod settings;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
