//! One L2 crate with separately owned implementation components.
extern crate self as core_services;
pub mod base;
pub mod edge;
pub mod http_server;
pub mod sse_event;
pub mod worker_host;
pub use base::*;

pub mod lifecycle;
pub use lifecycle::*;

#[path = "execution-and-scheduling/mod.rs"]
pub mod execution_and_scheduling;
pub use execution_and_scheduling::*;
