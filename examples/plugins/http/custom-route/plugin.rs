use agent_plugin_http::{ApiError, HttpRegistrar};
use axum::http::{Method, StatusCode};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
use std::{convert::Infallible, io};

const PATH: &str = "/api/v2/plugin-demo/missing";

pub struct HttpExample;

impl Plugin for HttpExample {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "tutorial.custom-http"
    }

    fn prepare(&self, registrar: HttpRegistrar) -> Result<HttpRegistrar, Infallible> {
        Ok(registrar)
    }

    fn inject(&self, _: &HttpRegistrar) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, registrar: &HttpRegistrar) -> io::Result<()> {
        // The context ties this registration to the current plugin activation.
        registrar.register(&ctx, Method::GET, PATH, missing_record)?;
        Ok(())
    }
}

async fn missing_record() -> Result<StatusCode, ApiError> {
    Err(ApiError::not_found(
        "plugin_demo.record_not_found",
        "Demo record not found",
    ))
}
