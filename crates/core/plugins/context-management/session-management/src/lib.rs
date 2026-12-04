//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_session_management;
pub mod codeagent;
pub mod plugin;
pub mod sessions;
pub mod storage;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
pub mod tool_recording;
pub mod turn_storage;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::tool_recording::ToolRecordingStorePlugin;
pub use plugin::{Activation, Factory};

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
