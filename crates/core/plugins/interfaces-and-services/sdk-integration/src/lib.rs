//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_sdk_integration;
pub mod capabilities;
pub mod edge;
pub mod events;
pub mod notifications;
pub mod plugin;
pub use plugin::browser::HTTP_ROUTES;
pub mod sse_event_bus;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
