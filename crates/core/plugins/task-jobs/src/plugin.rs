//! Lifecycle and service adapters for this logical plugin.

pub mod jobs;

mod factory;
pub use factory::{Activation, Factory};
