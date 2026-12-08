//! Service slots that stay in Core because they depend on Core's own crates or
//! on a transport runtime: the HTTP listener, edge transport, Worker host,
//! process lifecycle, operator maintenance, and host-scoped model inference.

extern crate self as core_runtime_services;

pub mod edge;
pub mod http_server;
pub mod lifecycle;
pub use lifecycle::*;
pub mod llm;

pub mod maintenance;
pub use maintenance::*;
pub mod prompt_model;

pub mod worker_host;
