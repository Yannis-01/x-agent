//! Cordis adapter for the bidirectional Agent Client Protocol.
mod agent;
mod descriptor;
mod env_access;
mod plugin;
mod session;
mod wire;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{AcpIntegrationPlugin, Factory};
