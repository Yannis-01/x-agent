//! Cordis adapter entry for the `tool_ask_user` L2 plugin.

mod event_envelope;
mod public_events;
mod question;

pub use question::{AskUserQuestionConfig, AskUserQuestionService, AskUserQuestionToolPlugin};

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// Assembly entry for this L2 plugin: mounts its components on the host context.
pub struct Factory;

/// One successful assembly. Dropping or deactivating it withdraws that assembly.
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// The logical plugin descriptor published in the core plugin catalog.
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }
    /// Reject accidental cross-L2 assembly. This is a wiring check, not an authorization credential.
    pub async fn activate<P: Plugin>(
        &self,
        context: &Context,
        component: P,
        config: P::Config,
    ) -> io::Result<Activation> {
        let source = std::any::type_name::<P>()
            .split("::")
            .next()
            .unwrap_or_default();
        if crate::DESCRIPTOR.crate_name != Some(source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "component belongs to another logical plugin",
            ));
        }
        let handle = context
            .plugin(component, config)
            .await
            .map_err(io::Error::other)?;
        Ok(Activation { handle })
    }
}
impl Activation {
    /// The fiber handle of the mounted assembly, for host-wide draining and observation.
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// Withdraws the assembly and returns the Cordis dispose report.
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
