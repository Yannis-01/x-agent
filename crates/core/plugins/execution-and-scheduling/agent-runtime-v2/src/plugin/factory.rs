use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle};
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;
use std::io;

#[derive(Default)]
pub struct Factory;

pub struct Activation(FiberHandle);

impl Factory {
    pub const fn new() -> Self {
        Self
    }

    pub fn descriptor(&self) -> &'static LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    pub async fn activate(self, context: &Context) -> io::Result<Activation> {
        context
            .plugin(self, ())
            .await
            .map(Activation)
            .map_err(io::Error::other)
    }
}

impl Activation {
    pub const fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    pub fn fiber(&self) -> &FiberHandle {
        &self.0
    }

    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.0.dispose().await.map_err(io::Error::other)
    }
}
