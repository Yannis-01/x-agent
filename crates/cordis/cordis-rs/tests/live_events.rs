//! Ordinary plugin installation publishes listeners during asynchronous apply.
use cordis_rs::{Event, Listener, PluginRunContext, Runtime, sdk::FunctionPlugin};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "live-apply.notice";
    type Args = ();
    type Output = ();
}
async fn scenario(fail: bool) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (entered, wait) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (release, gate) = tokio::sync::oneshot::channel();
    let gate = Mutex::new(Some(gate));
    let count = Arc::new(AtomicUsize::new(0));
    let called = count.clone();
    let installing = root.plugin(
        FunctionPlugin::new("live-apply", move |ctx: PluginRunContext, _: Arc<()>| {
            let called = called.clone();
            ctx.on(Listener::<Notice>::observer_sync(move |_, ()| {
                called.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }))
            .unwrap();
            entered.lock().unwrap().take().unwrap().send(()).unwrap();
            let gate = gate.lock().unwrap().take().unwrap();
            async move {
                gate.await.unwrap();
                if fail {
                    Err(std::io::Error::other("apply failed"))
                } else {
                    Ok(())
                }
            }
        }),
        (),
    );
    tokio::time::timeout(std::time::Duration::from_secs(3), wait)
        .await
        .expect("plugin did not start on call")
        .unwrap();
    root.parallel::<Notice>(()).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    let result = installing.await;
    if fail {
        assert!(result.is_err());
    } else {
        result.unwrap().dispose().await.unwrap();
    }
    root.parallel::<Notice>(()).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn live_apply_listener_is_visible_before_readiness_and_removed_after_disposal() {
    scenario(false).await;
}
#[tokio::test]
async fn failed_apply_revokes_an_early_public_listener() {
    scenario(true).await;
}
