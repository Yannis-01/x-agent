use cordis_plugin_example_contracts::{GreetingRequested, GreetingService};
use cordis_rs::{InjectSpec, Listener, ListenerOptions, LoggerService, Plugin, PluginRunContext};
use std::{io, path::PathBuf, sync::Arc};
const VERSION: &str = "v1";
#[derive(serde::Deserialize)]
pub struct GreetingConfig {
    pub prefix: String,
    #[serde(default)]
    pub cleanup: Option<PathBuf>,
    #[serde(default)]
    pub fail_apply: bool,
}
pub struct Greeting;
impl Plugin for Greeting {
    type Config = GreetingConfig;
    type Input = GreetingConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.greeting-plugin"
    }
    fn prepare(&self, config: GreetingConfig) -> io::Result<GreetingConfig> {
        if config.prefix.is_empty() {
            return Err(io::Error::other("prefix cannot be empty"));
        }
        Ok(config)
    }
    fn inject(&self, _: &GreetingConfig) -> InjectSpec {
        InjectSpec::none().require::<LoggerService>()
    }
    async fn apply(&self, ctx: PluginRunContext, config: &GreetingConfig) -> io::Result<()> {
        let _logger = ctx.service::<LoggerService>().map_err(io::Error::other)?;
        let _own_configuration = ctx.config_ref::<Greeting>().map_err(io::Error::other)?;
        if let Some(path) = config.cleanup.clone() {
            ctx.defer_sync("greeting resource", move || std::fs::write(path, VERSION))
                .map_err(io::Error::other)?;
        }
        let cancelled = ctx.cancellation();
        let prefix = config.prefix.clone();
        ctx.publish(Arc::new(GreetingService(Arc::new(move |name| {
            if cancelled.is_cancelled() {
                return Err("plugin stopped".into());
            }
            Ok(format!("{VERSION}: {prefix} {name}"))
        }))))
        .map_err(io::Error::other)?;
        let prefix = config.prefix.clone();
        ctx.on::<GreetingRequested>(
            ListenerOptions::global(),
            Listener::responder(move |_, name| {
                let prefix = prefix.clone();
                async move { Ok(Some(format!("{VERSION}: {prefix} {name}"))) }
            }),
        )
        .map_err(io::Error::other)?;
        if config.fail_apply {
            return Err(io::Error::other(
                "fixture failed after publishing resources",
            ));
        }
        Ok(())
    }
}
