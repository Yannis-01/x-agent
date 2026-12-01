mod greeting;
mod plugin;

use cordis_rs::Runtime;
use greeting::GreetingService;
use plugin::greeting_plugin;
use tokio::runtime::Handle;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .plugin(greeting_plugin(), "Hello".into())
        .await
        .unwrap();

    let greeting = context.get::<GreetingService>().unwrap();
    let name = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "CodeAgent".into());
    println!(
        "{}",
        greeting.call(|greeting, _| greeting.greet(&name)).unwrap()
    );

    fiber.dispose().await.unwrap();
    assert!(context.get::<GreetingService>().is_err());
}

#[cfg(test)]
#[path = "tests/plugin.rs"]
mod tests;
