//! Lifecycle and service adapters for this logical plugin.
pub mod approval;
pub mod gateway;

mod factory;
mod file_access;
pub use factory::{Activation, Factory};
pub use file_access::{FileAccessPolicyConfig, FileAccessPolicyPlugin};
