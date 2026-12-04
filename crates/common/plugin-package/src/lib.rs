//! Reusable signed archive verification. This crate cannot install or route plugins.
mod compatibility;
mod isolation;
mod manifest;
mod package;
mod state_schema;
pub mod version_range;
pub use compatibility::HostCompatibility;
pub use isolation::{IsolationKind, IsolationProfile};
pub use manifest::*;
pub use package::*;
pub use state_schema::{StateSchema, StateSchemaError};
