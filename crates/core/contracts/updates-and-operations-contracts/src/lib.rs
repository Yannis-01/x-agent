//! Contracts of the `updates_and_operations` plugin: its domain port, the
//! in-process Service slot, and the transport DTOs of the update endpoints.
//!
//! The plugin implementation, the SDK integration that exposes it, and clients
//! depend on this crate instead of the implementation crate.

pub mod service;
pub mod recovery;
pub mod updates;
pub mod wire;
