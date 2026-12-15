//! Plugin-owned event HTTP routes. The host supplies protocol handlers.
use axum::{extract::Request, http::Method, response::Response};
use context_management_contracts::services::EventReadService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::HttpServerService;
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io, sync::Arc};

use super::session_events::{self, SessionEventsConfig};

pub type EventHttpHandler = Arc<dyn Fn(Request) -> BoxFuture<'static, Response> + Send + Sync>;

#[derive(Clone)]
pub struct EventHttpConfig {
    pub instance: EventHttpHandler,
    pub global: EventHttpHandler,
    /// 宿主提供的会话隔离能力；持久事件读取器由当前代次的 EventReadService 解析。
    pub session_events: SessionEventsConfig,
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
        InjectSpec::none()
            .require::<HttpServerService>()
            .require::<EventReadService>()
    }
    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> io::Result<()> {
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        let reader = ctx
            .service_snapshot::<EventReadService>()
            .map_err(io::Error::other)?;
        for (path, handler) in [
            ("/api/v1/event", config.instance.clone()),
            ("/api/v2/event", config.instance.clone()),
            ("/api/v2/global/event", config.global.clone()),
            ("/api/v1/global/event", config.global.clone()),
        ] {
            registrar.register(&ctx, Method::GET, path, move |request: Request| {
                handler(request)
            })?;
        }
        session_events::register(&ctx, &registrar, reader, config.session_events.clone())?;
        Ok(())
    }
}
