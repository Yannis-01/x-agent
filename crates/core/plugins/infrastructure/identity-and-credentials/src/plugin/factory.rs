//! The logical owner is stable while its Cordis components retain their service names.
use super::{LoginProviderPlugin, LoginProviderPluginConfig};
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin, PreparedPlugin};
use std::io;

#[cfg(test)]
#[path = "../../tests/unit/plugin/tests/factory.rs"]
mod tests;

pub struct Factory;
pub struct Activation {
    handle: FiberHandle,
}

struct PendingActivation {
    handle: FiberHandle,
    dispose_on_drop: bool,
}

impl Drop for PendingActivation {
    fn drop(&mut self) {
        if self.dispose_on_drop {
            self.handle.request_dispose();
        }
    }
}

impl Factory {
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
        Self::validate_component::<P>()?;
        let prepared = PreparedPlugin::prepare(component, config).map_err(io::Error::other)?;
        let handle = context.spawn(prepared).await.map_err(io::Error::other)?;
        let mut pending = PendingActivation {
            handle,
            dispose_on_drop: true,
        };
        if let Err(error) = pending.handle.ready().await {
            // The failed Fiber still owns its configuration and instance lock.
            let _ = pending.handle.dispose().await;
            return Err(io::Error::other(error));
        }
        pending.dispose_on_drop = false;
        Ok(Activation {
            handle: pending.handle.clone(),
        })
    }

    /// Prepare a provider generation for the trusted host's Loader or service slot.
    pub fn prepare_login_provider(
        &self,
        config: LoginProviderPluginConfig,
    ) -> io::Result<PreparedPlugin<LoginProviderPlugin>> {
        Self::validate_component::<LoginProviderPlugin>()?;
        PreparedPlugin::prepare(LoginProviderPlugin, config).map_err(io::Error::other)
    }

    fn validate_component<P: Plugin>() -> io::Result<()> {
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
        Ok(())
    }
}
impl Activation {
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
