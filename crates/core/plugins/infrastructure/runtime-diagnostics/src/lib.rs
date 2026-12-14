//! Runtime storage fault observation and shutdown diagnostics.
pub mod archive;
pub mod health;
pub mod http_metrics;

mod plugin;
pub use plugin::PrimaryWatchPlugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
