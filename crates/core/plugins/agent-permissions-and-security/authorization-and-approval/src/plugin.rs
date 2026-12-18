//! Lifecycle and service adapters for this logical plugin.
pub mod approval;
pub mod gateway;
pub mod kernel_policy;

mod factory;
pub use factory::{Activation, Factory};
