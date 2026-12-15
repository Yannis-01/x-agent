//! Core scope admission built on the single Cordis runtime.
mod plugin;
pub use plugin::{CorePrimitivesPlugin, LaunchContextPlugin, RecoveryPlugin};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
