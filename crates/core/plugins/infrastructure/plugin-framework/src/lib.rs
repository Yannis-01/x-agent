//! Core plugin ownership, mounting and reverse-order disposal on Cordis.
mod plugin;
pub use plugin::*;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
