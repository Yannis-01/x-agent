#[path = "../events/plugin.rs"]
mod events;
#[path = "../hello/greeting.rs"]
mod greeting;
#[path = "../hello/plugin.rs"]
mod hello;
mod plugin;

use cordis_rs::{FiberState, PreparedPlugin, Runtime};
use events::{EventsPlugin, TickSource};
use hello::GreetingPlugin;
use plugin::AnnouncementPlugin;
use std::sync::{Arc, Mutex, atomic::AtomicUsize};

async fn exercise() -> Vec<String> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let announcement = ctx
        .spawn(PreparedPlugin::prepare(AnnouncementPlugin, messages.clone()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );

    let events = ctx
        .spawn(PreparedPlugin::prepare(EventsPlugin, Arc::new(AtomicUsize::new(0))).unwrap())
        .await
        .unwrap();
    let source = ctx.lookup_service::<TickSource>().unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );
    source.emit(&ctx, 1).await.unwrap();
    assert!(messages.lock().unwrap().is_empty());

    let hello = ctx
        .spawn(PreparedPlugin::prepare(GreetingPlugin, "Hello".into()).unwrap())
        .await
        .unwrap();
    let first = announcement.ready().await.unwrap();
    assert_eq!(first.state, FiberState::Active);
    source.emit(&ctx, 2).await.unwrap();
    assert_eq!(*messages.lock().unwrap(), ["Hello, tick 2!"]);

    hello.dispose().await.unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );
    source.emit(&ctx, 3).await.unwrap();
    assert_eq!(*messages.lock().unwrap(), ["Hello, tick 2!"]);

    let hello = ctx
        .spawn(PreparedPlugin::prepare(GreetingPlugin, "Welcome".into()).unwrap())
        .await
        .unwrap();
    let second = announcement.ready().await.unwrap();
    assert_eq!(second.state, FiberState::Active);
    assert_ne!(second.generation_id, first.generation_id);
    source.emit(&ctx, 4).await.unwrap();

    events.dispose().await.unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );
    assert!(ctx.lookup_service::<TickSource>().is_err());
    announcement.dispose().await.unwrap();
    hello.dispose().await.unwrap();
    let result = messages.lock().unwrap().clone();
    assert_eq!(result, ["Hello, tick 2!", "Welcome, tick 4!"]);
    result
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    for message in exercise().await {
        println!("{message}");
    }
}

#[cfg(test)]
#[path = "tests/plugin.rs"]
mod tests;
