//! Runtime storage fault observation and shutdown diagnostics.
mod plugin;
pub use plugin::PrimaryWatchPlugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
