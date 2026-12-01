mod plugin;

use cordis_rs::{Runtime, sdk::FunctionPlugin};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();

    let hello = FunctionPlugin::new("hello", plugin::apply);
    let fiber = root.plugin(hello, ()).await?;

    fiber.dispose().await?;
    Ok(())
}
