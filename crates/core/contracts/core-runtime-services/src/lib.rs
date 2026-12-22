//! Service slots that stay in Core because they depend on Core's own crates or
//! on a transport runtime: the HTTP listener, edge transport, Worker host,
//! process lifecycle, operator maintenance, and host-scoped model inference.

extern crate self as core_runtime_services;

/// Product version reported by the running service and command hosts.
pub const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub mod edge;
pub mod event_scopes;
pub mod http_server;
pub mod inspector;
pub mod lifecycle;
pub mod public_events;
pub use lifecycle::*;
pub mod llm;
pub mod recovery;

pub mod maintenance;
pub use maintenance::*;
pub mod server_lifecycle;

pub mod worker_host;

pub mod shutdown;

/// Bidirectional Agent Client Protocol transport and host operations.
pub mod acp;
