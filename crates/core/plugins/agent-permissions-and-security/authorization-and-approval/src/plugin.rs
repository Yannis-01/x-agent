//! Lifecycle and service adapters for this logical plugin.
pub mod approval;
pub mod gateway;

mod factory;
pub use factory::{Activation, Factory};
