//! Plugin-owned event HTTP routes. The host supplies protocol handlers.
use axum::{extract::Request, http::Method, response::Response};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::HttpServerService;
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io, sync::Arc};

pub type EventHttpHandler = Arc<dyn Fn(Request) -> BoxFuture<'static, Response> + Send + Sync>;

#[derive(Clone)]
pub struct EventHttpConfig {
    pub instance: EventHttpHandler,
    pub snapshot: EventHttpHandler,
    pub global: EventHttpHandler,
}

pub struct EventHttpPlugin;

impl Plugin for EventHttpPlugin {
    type Config = EventHttpConfig;
    type Input = EventHttpConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "codeagent.event-http"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<HttpServerService>()
    }
    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> io::Result<()> {
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        for (path, handler) in [
            ("/api/v1/event", config.instance.clone()),
            ("/api/v2/event", config.instance.clone()),
            ("/api/v2/event/snapshot", config.snapshot.clone()),
            ("/api/v2/global/event", config.global.clone()),
            ("/api/v1/event/snapshot", config.snapshot.clone()),
            ("/api/v1/global/event", config.global.clone()),
        ] {
            registrar.register(&ctx, Method::GET, path, move |request: Request| {
                handler(request)
            })?;
        }
        Ok(())
    }
}
