//! Read-only debug projections of an explicitly selected Core runtime scope.
mod plugin;
pub use plugin::DebugSessionsPlugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
