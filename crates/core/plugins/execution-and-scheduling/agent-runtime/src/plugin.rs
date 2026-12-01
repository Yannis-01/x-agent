//! Lifecycle and service adapters for this logical plugin.
pub mod agent_loop;
pub mod application;
pub mod effects;
pub mod recovery;

mod factory;
pub use factory::{Activation, Factory};
