#[path = "../events/plugin.rs"]
mod events;
#[path = "../hello/greeting.rs"]
mod greeting;
#[path = "../hello/plugin.rs"]
mod hello;
mod plugin;

use cordis_rs::{FiberState, Runtime};
use events::{EventsPlugin, TickSource};
use hello::greeting_plugin;
use plugin::AnnouncementPlugin;
use std::sync::{Arc, Mutex, atomic::AtomicUsize};

async fn exercise() -> Vec<String> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let announcement = ctx
        .plugin(AnnouncementPlugin, messages.clone())
        .await
        .unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );

    let events = ctx
        .plugin(EventsPlugin, Arc::new(AtomicUsize::new(0)))
        .await
        .unwrap();
    let source = ctx.get::<TickSource>().unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );
    source
        .call_async(|source, caller| async move { source.emit(&caller, 1).await })
        .await
        .unwrap()
        .unwrap();
    assert!(messages.lock().unwrap().is_empty());

    let hello = ctx.plugin(greeting_plugin(), "Hello".into()).await.unwrap();
    let first = announcement.ready().await.unwrap();
    assert_eq!(first.state, FiberState::Active);
    source
        .call_async(|source, caller| async move { source.emit(&caller, 2).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*messages.lock().unwrap(), ["Hello, tick 2!"]);

    hello.dispose().await.unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );
    source
        .call_async(|source, caller| async move { source.emit(&caller, 3).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*messages.lock().unwrap(), ["Hello, tick 2!"]);

    let hello = ctx
        .plugin(greeting_plugin(), "Welcome".into())
        .await
        .unwrap();
    let second = announcement.ready().await.unwrap();
    assert_eq!(second.state, FiberState::Active);
    assert_ne!(second.generation_id, first.generation_id);
    source
        .call_async(|source, caller| async move { source.emit(&caller, 4).await })
        .await
        .unwrap()
        .unwrap();

    events.dispose().await.unwrap();
    assert_eq!(
        announcement.ready().await.unwrap().state,
        FiberState::Pending
    );
    assert!(ctx.get::<TickSource>().is_err());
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
