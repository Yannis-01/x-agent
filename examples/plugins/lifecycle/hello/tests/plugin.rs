use super::{GreetingService, greeting_plugin};
use cordis_rs::Runtime;
use cordis_rs::sdk::PropertyContextExt as _;
use tokio::runtime::Handle;

#[tokio::test]
async fn greeting_service_is_published_and_withdrawn_with_its_fiber() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(context.get::<GreetingService>().is_err());

    let fiber = context
        .plugin(greeting_plugin(), "Welcome".into())
        .await
        .unwrap();
    let greeting = context.get::<GreetingService>().unwrap();
    assert_eq!(
        greeting.call(|greeting, _| greeting.greet("Ada")).unwrap(),
        "Welcome, Ada!"
    );
    let service = context
        .reflect()
        .get::<GreetingService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(service.greet("Ada"), "Welcome, Ada!");

    fiber.dispose().await.unwrap();
    assert!(context.get::<GreetingService>().is_err());
    assert!(greeting.call(|greeting, _| greeting.greet("Ada")).is_err());
    // Withdrawal prevents new lookups; it does not invalidate an existing Arc.
    assert_eq!(service.greet("Ada"), "Welcome, Ada!");
}
