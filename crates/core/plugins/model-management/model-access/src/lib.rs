//! Model access and generation admission, independent of provider implementations.
mod plugin;
pub use plugin::{ModelProviderPlugin, ModelProviderService};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
