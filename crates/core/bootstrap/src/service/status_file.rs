//! Compatibility exports for bootstrap service status and local file writers.

pub use codeagent_plugin_updates_and_operations::status_file::{
    ReasonCode, ServiceState, ServiceStatus, StatusFile,
};
pub(super) use codeagent_plugin_updates_and_operations::status_file::{
    sync_private_file_parent, write_private_file,
};
