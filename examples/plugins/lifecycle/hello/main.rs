mod greeting;
mod plugin;

use cordis_rs::{PreparedPlugin, Runtime};
use greeting::GreetingService;
use plugin::GreetingPlugin;
use tokio::runtime::Handle;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let prepared = PreparedPlugin::prepare(GreetingPlugin, "Hello".into()).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();

    let greeting = context.lookup_service::<GreetingService>().unwrap();
    let name = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "CodeAgent".into());
    println!("{}", greeting.greet(&name));

    fiber.dispose().await.unwrap();
    assert!(context.lookup_service::<GreetingService>().is_err());
}

#[cfg(test)]
#[path = "tests/plugin.rs"]
mod tests;
