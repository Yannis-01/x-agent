//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_session_management;
pub mod codeagent;
pub mod plugin;
pub mod storage;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
pub mod turn_storage;

mod descriptor;
mod diagnostics;
mod shutdown_snapshot;
mod snapshot_worker;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
pub use shutdown_snapshot::capture_shutdown_snapshots;
pub use snapshot_worker::spawn_snapshot_worker;

/// Compatibility accessor for tests that hold a root `Context`.
pub trait ContextServiceSnapshot {
    fn service_snapshot<S>(
        &self,
    ) -> Result<std::sync::Arc<S>, cordis_plugin_sdk::ServiceLookupError>
    where
        S: cordis_plugin_sdk::Service;
}

impl ContextServiceSnapshot for cordis_plugin_sdk::Context {
    fn service_snapshot<S>(
        &self,
    ) -> Result<std::sync::Arc<S>, cordis_plugin_sdk::ServiceLookupError>
    where
        S: cordis_plugin_sdk::Service,
    {
        let service = self.get::<S>()?;
        Ok(std::sync::Arc::clone(
            service.trace(self.clone()).original(),
        ))
    }
}

mod env_access;
pub mod session_recovery;
