use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io};

struct GreetingPlugin;

impl Plugin for GreetingPlugin {
    type Config = String;
    type Input = String;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "example.greeting"
    }
    fn prepare(&self, config: String) -> Result<String, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &String) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, name: &String) -> io::Result<()> {
        println!("hello, {name}");
        ctx.defer_sync("greeting cleanup", || {
            println!("greeting stopped");
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let greeting = root.plugin(GreetingPlugin, "CodeAgent".to_owned()).await?;
    assert_eq!(greeting.ready().await?.state, FiberState::Active);
    let report = greeting.retire().await?;
    assert!(report.cleanup_failures.is_empty());
    Ok(())
}
