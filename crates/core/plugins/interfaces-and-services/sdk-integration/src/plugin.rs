//! Lifecycle and service adapters for this logical plugin.
pub mod browser;
pub mod edge;
pub mod event_http;
pub mod events;
pub mod notifications;
pub mod public_events;
pub mod sdk_event_adapter;
pub mod sdk_http_adapter;
pub mod session_events;
pub mod sse_event_bus;
pub mod updates;

mod factory;
pub use factory::{Activation, Factory};
