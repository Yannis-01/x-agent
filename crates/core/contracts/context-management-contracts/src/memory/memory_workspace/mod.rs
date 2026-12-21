//! memory-workspace plugin contract: workspace memory listing, scanning and recall injection port.

pub mod api;
pub mod service;
pub mod types;

pub use api::*;
pub use service::*;
pub use types::*;
