//! Lifecycle and service adapters for this logical plugin.
pub mod edge;
pub mod events;
pub mod notifications;

mod factory;
pub use factory::{Activation, Factory};
