//! Reusable signed archive verification. This crate cannot install or route plugins.
mod manifest;
mod package;
pub use manifest::*;
pub use package::*;
