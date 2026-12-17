//! Cordis service publication. Standard streams are only used when supplied by the host.
mod factory;
pub use factory::Factory;

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::acp::{
    AcpEndpoint, AcpIntegrationService, AcpKernel, AcpKernelService, AcpTransport,
};
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io, sync::Arc};

/// Publishes the default ACP endpoint once a kernel binding is available.
pub struct AcpIntegrationPlugin;

struct Endpoint {
    connection: Arc<tokio::sync::Mutex<()>>,
    kernel: Arc<dyn AcpKernel>,
    version: String,
    retirement: core_runtime_services::acp::AcpCancellation,
}

impl AcpEndpoint for Endpoint {
    fn serve(&self, transport: AcpTransport) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            let _connection = self.connection.try_lock().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "ACP kernel already has an IDE connection",
                )
            })?;
            crate::wire::serve(
                transport,
                self.kernel.clone(),
                &self.version,
                &self.retirement,
            )
            .await
        })
    }
}

impl Plugin for AcpIntegrationPlugin {
    type Config = String;
    type Input = String;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }
    fn prepare(&self, version: String) -> Result<String, Infallible> {
        Ok(version)
    }
    fn inject(&self, _: &String) -> InjectSpec {
        InjectSpec::none().require::<AcpKernelService>()
    }
    async fn apply(&self, ctx: PluginRunContext, version: &String) -> io::Result<()> {
        let kernel = ctx
            .get::<AcpKernelService>()
            .map_err(io::Error::other)?
            .call(|service, _| service.0.clone())
            .map_err(io::Error::other)?;
        let endpoint = Endpoint {
            connection: Default::default(),
            kernel,
            version: version.clone(),
            retirement: ctx.cancellation(),
        };
        let connection = endpoint.connection.clone();
        ctx.defer("drain ACP connection", move || async move {
            drop(connection.lock().await);
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(AcpIntegrationService(Arc::new(endpoint))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
