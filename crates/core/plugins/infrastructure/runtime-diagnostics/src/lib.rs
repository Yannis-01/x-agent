//! Runtime storage fault observation and shutdown diagnostics.
pub mod archive;
pub mod health;
pub mod http_metrics;
pub mod worker_dependencies;
pub mod worker_probe;

mod plugin;
pub use plugin::PrimaryWatchPlugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
