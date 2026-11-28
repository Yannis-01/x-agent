mod plugin;

use cordis_rs::{PreparedPlugin, Runtime, sdk::FunctionPlugin};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();

    let hello = FunctionPlugin::new("hello", plugin::apply);
    let prepared = PreparedPlugin::prepare(hello, ())?;
    let fiber = root.spawn(prepared).await?;

    fiber.dispose().await?;
    Ok(())
}
