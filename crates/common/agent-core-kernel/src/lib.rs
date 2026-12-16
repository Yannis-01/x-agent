//! Framework-independent Agent execution state machine.
//!
//! Hosts supply all durable storage, model, authorization/tool and event capabilities.
#![forbid(unsafe_code)]
pub mod digest;
pub mod r#loop;
pub use r#loop::{AgentKernel, DefaultContextAssembler, KernelHandle, KernelPorts};
