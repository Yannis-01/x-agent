//! Run a private Core with an ACP stdio connection. Pass an isolated Core data directory.
use codeagent_sdk::ClientOptions;
use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::acp::{
    AcpIntegrationService, AcpKernel, AcpKernelService, AcpTransport,
};
use std::{convert::Infallible, io, path::PathBuf, sync::Arc};

struct Binding;
impl Plugin for Binding {
    type Config = Arc<dyn AcpKernel>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.acp.sdk"
    }
    fn prepare(&self, c: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(c)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, k: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(AcpKernelService(k.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
// The IDE host declares only the replaceable ACP service.
struct Ide;
impl Plugin for Ide {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "example.acp.ide"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<AcpIntegrationService>()
    }
    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), Infallible> {
        Ok(())
    }
}
#[tokio::main]
async fn main() -> io::Result<()> {
    let data = std::env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::other("expected a Core data directory"))?;
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(io::Error::other)?;
    let token = hex::encode(secret);
    let server = core_bootstrap::LocalService::open(
        &PathBuf::from(data),
        "127.0.0.1:0".parse().map_err(io::Error::other)?,
        &token,
    )
    .await?;
    let ctx = server.cordis_context();
    let address = server.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = server.serve_until(async move {
        let _ = stopped.await;
    });
    tokio::pin!(server);
    let connection = async {
        let mut client = ClientOptions::new(
            format!("http://{address}"),
            codeagent_sdk::sdk_app_id(),
            codeagent_sdk::sdk_api_key(),
        );
        client.auth_token = Some(token);
        let kernel = core_bootstrap::cli::local_acp_kernel(
            codeagent_acp_sdk::acp_sdk_kernel(client).await?,
            ctx.clone(),
        );
        let _binding = ctx
            .plugin(Binding, kernel)
            .await
            .map_err(io::Error::other)?;
        let fiber = codeagent_plugin_acp_integration::Factory
            .activate(&ctx, env!("CARGO_PKG_VERSION").into())
            .await?;
        fiber.ready().await.map_err(io::Error::other)?;
        let ide = ctx.plugin(Ide, ()).await.map_err(io::Error::other)?;
        let endpoint = ide
            .context()
            .get::<AcpIntegrationService>()
            .map_err(io::Error::other)?
            .call(|s, _| s.0.clone())
            .map_err(io::Error::other)?;
        let transport = AcpTransport::new(tokio::io::stdin(), tokio::io::stdout());
        let cancellation = transport.cancellation.clone();
        let serve = endpoint.serve(transport);
        tokio::pin!(serve);
        tokio::select! {
            result=&mut serve=>result,
            result=shutdown_signal()=>{result?;cancellation.cancel();serve.await}
        }
    };
    let result = tokio::select! {
        stopped=&mut server=>return stopped.and(Err(io::Error::other("Core stopped before the IDE disconnected"))),
        result=connection=>result,
    };
    let _ = stop.send(());
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .map_err(io::Error::other)?;
    result.and(closed)
}

async fn shutdown_signal() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {result=tokio::signal::ctrl_c()=>result,_=terminate.recv()=>Ok(())}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}
