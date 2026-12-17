use super::AcpIntegrationPlugin;
use cordis_plugin_sdk::{Context, FiberHandle};
use std::io;

/// Mounts the default ACP implementation and returns its generation for disposal.
pub struct Factory;
impl Factory {
    /// Mount on the host's context. Readiness follows the kernel binding.
    pub async fn activate(&self, context: &Context, version: String) -> io::Result<FiberHandle> {
        context
            .plugin(AcpIntegrationPlugin, version)
            .await
            .map_err(io::Error::other)
    }
}
