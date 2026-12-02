//! Lifecycle and service adapters for this logical plugin.
pub mod edge;
pub mod events;
pub mod notifications;
pub mod updates;

mod factory;
pub use factory::{Activation, Factory};
