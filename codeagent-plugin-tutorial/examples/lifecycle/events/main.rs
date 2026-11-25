mod plugin;

use cordis_kernel::{PreparedPlugin, Routing, Runtime};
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
    let plugin = PreparedPlugin::prepare(EventsPlugin, counter.clone()).unwrap();
    let fiber = ctx.spawn(plugin).await.unwrap();
    ctx.try_service::<TickSource>()
        .unwrap()
        .emit(&ctx, 2)
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    println!("active: 2");

    fiber.dispose().await.unwrap();
    assert!(ctx.try_service::<TickSource>().is_err());
    ctx.emit::<Tick>(Routing::Global, 3).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    println!("disposed: 2");
}
