use super::{GreetingPlugin, GreetingService};
use cordis_rs::{PreparedPlugin, Runtime};
use tokio::runtime::Handle;

#[tokio::test]
async fn greeting_service_is_published_and_withdrawn_with_its_fiber() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(context.lookup_service::<GreetingService>().is_err());

    let prepared = PreparedPlugin::prepare(GreetingPlugin, "Welcome".into()).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();
    let service = context.lookup_service::<GreetingService>().unwrap();
    assert_eq!(service.greet("Ada"), "Welcome, Ada!");

    fiber.dispose().await.unwrap();
    assert!(context.lookup_service::<GreetingService>().is_err());
    // Withdrawal prevents new lookups; it does not invalidate an existing Arc.
    assert_eq!(service.greet("Ada"), "Welcome, Ada!");
}
