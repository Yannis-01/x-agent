//! A host keeps the same service lookup when the Cordis provider is replaced.
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Runtime};
use core_runtime_services::acp::{AcpEndpoint, AcpIntegrationService, AcpTransport};
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Peer(&'static str);
impl AcpEndpoint for Peer {
    fn serve(&self, mut t: AcpTransport) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move { t.output.write_all(self.0.as_bytes()).await })
    }
}
struct Provider;
impl Plugin for Provider {
    type Config = &'static str;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.acp.provider"
    }
    fn prepare(&self, version: Self::Config) -> Result<Self::Config, Infallible> {
        Ok(version)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, version: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(AcpIntegrationService(Arc::new(Peer(version)))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
async fn connect(ctx: &Context) -> String {
    let service = ctx
        .get::<AcpIntegrationService>()
        .unwrap()
        .call(|s, _| s.0.clone())
        .unwrap();
    let (mut caller, remote) = tokio::io::duplex(128);
    let (input, output) = tokio::io::split(remote);
    service
        .serve(AcpTransport::new(input, output))
        .await
        .unwrap();
    let mut reply = String::new();
    caller.read_to_string(&mut reply).await.unwrap();
    reply
}
#[tokio::test]
async fn replacement_is_discovered_through_the_original_contract() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let first = context.plugin(Provider, "original").await.unwrap();
    assert_eq!(connect(&context).await, "original");
    first.dispose().await.unwrap();
    assert!(context.get::<AcpIntegrationService>().is_err());
    let replacement = context.plugin(Provider, "replacement").await.unwrap();
    assert_eq!(connect(&context).await, "replacement");
    replacement.dispose().await.unwrap();
}
