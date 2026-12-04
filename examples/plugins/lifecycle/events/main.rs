mod plugin;

use cordis_rs::Runtime;
use plugin::{EventsPlugin, Tick, TickSource};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let counter = Arc::new(AtomicUsize::new(0));
    let fiber = ctx.plugin(EventsPlugin, counter.clone()).await.unwrap();
    ctx.get::<TickSource>()
        .unwrap()
        .call_async(|source, caller| async move { source.emit(&caller, 2).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    println!("active: 2");

    fiber.dispose().await.unwrap();
    assert!(ctx.get::<TickSource>().is_err());
    ctx.parallel::<Tick>(3).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    println!("disposed: 2");
}

#[cfg(test)]
#[path = "tests/plugin.rs"]
mod tests;
