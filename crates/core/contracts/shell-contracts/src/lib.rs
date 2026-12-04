//! Provider-neutral shell execution contract and its Cordis Service slot.
//!
//! The port is consumed by the shell tools; the Service slot is published by
//! the `tool_shell` plugin and must only be depended on by that plugin and its
//! direct consumers.

mod service;
mod shell;

pub use service::ShellExecutorService;
pub use shell::*;
