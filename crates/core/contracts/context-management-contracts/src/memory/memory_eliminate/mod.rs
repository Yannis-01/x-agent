//! memory-eliminate plugin contract: memory limit enforcement and eviction port.

pub mod api;
pub mod service;
pub mod types;

pub use api::*;
pub use service::*;
pub use types::*;
