use codeagent_plugin_tool_execution::ToolCatalog;
use codeagent_tutorial_greet_tool::{GreetToolConfig, GreetToolPlugin};
use cordis_rs::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut config = GreetToolConfig::default();
    let name = args.next().unwrap_or_else(|| "CodeAgent".into());
    if let Some(greeting) = args.next() {
        config.greeting = greeting;
    }
    match (args.next().as_deref(), args.next()) {
        (Some("--uppercase"), None) => config.uppercase = true,
        (None, None) => {}
        _ => return Err("usage: greet-tool [name] [greeting] [--uppercase]".into()),
    }
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(GreetToolPlugin, config)?)
        .await?;
    let catalog = context.lookup_service::<ToolCatalog>()?;
    let input = serde_json::json!({"name": name}).to_string();
    let result = catalog.invoke("greet", input);
    fiber.dispose().await?;
    println!("{}", result?);
    Ok(())
}
