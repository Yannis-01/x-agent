//! Cordis adapter entry for the tool_shell L2 plugin.

pub mod foreground;
pub mod shell;
mod suite;

pub use foreground::{
    ShellForegroundConfig, ShellForegroundPlugin, ShellForegroundPluginError, bash_rewriter,
    powershell_rewriter,
};
pub use shell::{ShellExecutorPlugin, ShellExecutorPluginConfig};
pub use suite::{ShellToolConfig, ToolShellConfig, ToolShellPlugin, ToolShellPluginError};
pub mod factory;

pub struct Factory;
pub struct Activation {
    handle: cordis_plugin_sdk::FiberHandle,
}

impl Factory {
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Reject accidental cross-L2 assembly. This is a wiring check, not an authorization credential.
    pub async fn activate<P: cordis_plugin_sdk::Plugin>(
        &self,
        context: &cordis_plugin_sdk::Context,
        component: P,
        config: P::Config,
    ) -> std::io::Result<Activation> {
        let source = std::any::type_name::<P>()
            .split("::")
            .next()
            .unwrap_or_default();
        if crate::DESCRIPTOR.crate_name != Some(source) {
            let _ = config;
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "component belongs to another logical plugin",
            ));
        }
        let handle = context
            .plugin(component, config)
            .await
            .map_err(std::io::Error::other)?;
        Ok(Activation { handle })
    }
}

impl Activation {
    pub fn fiber(&self) -> &cordis_plugin_sdk::FiberHandle {
        &self.handle
    }

    pub async fn deactivate(self) -> std::io::Result<cordis_plugin_sdk::DisposeReport> {
        self.handle.dispose().await.map_err(std::io::Error::other)
    }
}
