//! Cordis adapter: registers the HTTP fetch provider into the web seam.

use crate::{HttpFetchLimits, HttpFetchProvider};
use cordis_plugin_sdk::{
    Context, DisposeReport, FiberHandle, InjectSpec, Plugin, PluginRunContext, Service,
};
use std::{convert::Infallible, io, sync::Arc};
use web_contracts::WebRuntime;

/// Trusted host-supplied configuration. No product defaults live in this plugin.
#[derive(Clone, Debug)]
pub struct WebFetchHttpConfig {
    pub limits: HttpFetchLimits,
}

/// Publishes the web access seam as a Cordis service. It owns the provider
/// registries; provider plugins register into it.
pub struct WebRuntimePlugin;

impl Plugin for WebRuntimePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WebRuntime::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), io::Error> {
        context
            .provide(Arc::new(WebRuntime::new()))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
/// Registers the anonymous HTTP(S) fetch provider with [`WebRuntime`].
pub struct WebFetchHttpPlugin;

impl Plugin for WebFetchHttpPlugin {
    type Config = WebFetchHttpConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<WebRuntime>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), io::Error> {
        let runtime = context
            .service_snapshot::<WebRuntime>()
            .map_err(io::Error::other)?;
        let provider = Arc::new(HttpFetchProvider::new(config.limits).map_err(io::Error::other)?);
        let registration = runtime.register_fetch(provider).map_err(io::Error::other)?;
        // The registration is owned by this fiber: retiring the fiber drops the
        // receipt, which removes the provider from the seam.
        context
            .defer("web-fetch-http", move || async move {
                drop(registration);
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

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
