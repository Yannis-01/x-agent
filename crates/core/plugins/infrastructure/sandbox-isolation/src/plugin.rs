//! Lifecycle and service adapters for this logical plugin.
pub mod executor;
pub mod wasm_host;
pub mod worker_host;

mod factory;
pub use factory::{Activation, Factory};
