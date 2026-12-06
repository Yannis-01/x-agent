use std::io;

use cordis_plugin_sdk::{Context, FiberHandle};
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

/// Activates the TUI command group.
pub struct Factory;

impl Factory {
    /// Return the logical plugin descriptor.
    pub fn descriptor(&self) -> &'static LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Mount the command group in the supplied context.
    pub async fn activate(&self, context: &Context) -> io::Result<FiberHandle> {
        context
            .plugin(super::TuiCommandGroupPlugin, None)
            .await
            .map_err(io::Error::other)
    }
}
