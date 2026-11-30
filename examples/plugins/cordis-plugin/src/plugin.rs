use cordis_plugin_example_contracts::{GreetingRequested, GreetingService};
use cordis_rs::{InjectSpec, Listener, ListenerOptions, LoggerService, Plugin, PluginRunContext};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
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
        let _logger = ctx
            .service_snapshot::<LoggerService>()
            .map_err(io::Error::other)?;
        let _own_configuration = ctx.config_ref::<Greeting>().map_err(io::Error::other)?;
        let closed = Arc::new(AtomicBool::new(false));
        let closing = closed.clone();
        let cleanup = config.cleanup.clone();
        // Cancellation stops new work; admitted leases keep this resource usable
        // until its actual cleanup, after provider reader drain.
        ctx.defer_sync("greeting resource", move || {
            closing.store(true, Ordering::Release);
            if let Some(path) = cleanup {
                std::fs::write(path, VERSION)?;
            }
            Ok::<_, io::Error>(())
        })
        .map_err(io::Error::other)?;
        let prefix = config.prefix.clone();
        ctx.provide(Arc::new(GreetingService(Arc::new(move |name| {
            if closed.load(Ordering::Acquire) {
                return Err("plugin stopped".into());
            }
            Ok(format!("{VERSION}: {prefix} {name}"))
        }))))
        .map_err(io::Error::other)?;
        let prefix = config.prefix.clone();
        ctx.on::<GreetingRequested>(
            Listener::responder(move |_, name| {
                let prefix = prefix.clone();
                async move { Ok(Some(format!("{VERSION}: {prefix} {name}"))) }
            })
            .options(ListenerOptions::global()),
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
