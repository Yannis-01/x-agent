//! Lifecycle and service adapters for this logical plugin.
pub mod file_access;
pub mod file_system;
pub mod fs_observation_policy;

mod factory;
pub use factory::{Activation, Factory};
pub use file_access::{FileAccessPolicyConfig, FileAccessPolicyPlugin};
pub use file_system::{FileSystemConfig, FileSystemPlugin};
pub use fs_observation_policy::{FsObservationPolicyConfig, FsObservationPolicyPlugin};
