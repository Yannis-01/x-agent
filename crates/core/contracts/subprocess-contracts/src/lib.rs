//! Provider-neutral subprocess execution contract and its Cordis Service slot.
//!
//! The batch port is consumed by tools and shell implementations; the streaming
//! port is consumed by owners of long-lived processes such as MCP stdio servers.
//! The Service slot is published by the `local_subprocess_executor` plugin and
//! must only be depended on by that plugin and its direct consumers.

mod service;
mod streaming;
mod subprocess;

pub use service::SubprocessExecutorService;
pub use streaming::*;
pub use subprocess::*;
