//! Lifecycle and service adapters for this logical plugin.
pub mod approval;
pub mod gateway;
pub mod permission_approval;
pub mod permission_evaluate;

mod factory;
pub use factory::{Activation, Factory};
