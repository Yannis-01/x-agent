//! Provider-neutral subprocess execution contract and its Cordis Service slot.
//!
//! The port is consumed by tools and shell implementations; the Service slot is
//! published by the `local_subprocess_executor` plugin and must only be depended
//! on by that plugin and its direct consumers.

mod service;
mod subprocess;

pub use service::SubprocessExecutorService;
pub use subprocess::*;
