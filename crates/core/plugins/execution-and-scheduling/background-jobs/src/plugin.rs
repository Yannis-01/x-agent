//! Lifecycle and service adapters for this logical plugin.
pub mod background;
pub mod scheduler;

mod factory;
pub use factory::{Activation, Factory};
