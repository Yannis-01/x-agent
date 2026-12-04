use super::*;
use cordis_plugin_sdk::{FiberState, Runtime, sdk::FunctionPlugin};
use std::time::Duration;
use tokio::sync::Notify;

/// UT for a delayed retirement callback after a new generation binds the same handle.
#[tokio::test]
async fn ut_retiring_generation_cannot_clear_a_successor() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let slot = Arc::new(PlatformLoginBinding::default());
    let cleanup_started = Arc::new(Notify::new());
    let release_cleanup = Arc::new(Notify::new());
    let first = {
        let slot = slot.clone();
        let cleanup_started = cleanup_started.clone();
        let release_cleanup = release_cleanup.clone();
        FunctionPlugin::new("first binding", move |ctx: PluginRunContext, _: Arc<()>| {
            let slot = slot.clone();
            let cleanup_started = cleanup_started.clone();
            let release_cleanup = release_cleanup.clone();
            async move {
                slot.bind(&ctx, "first binding", "first")?;
                ctx.defer("delay first cleanup", move || async move {
                    cleanup_started.notify_one();
                    release_cleanup.notified().await;
                    Ok::<_, io::Error>(())
                })
                .map_err(|_| LoginError::ProviderUnavailable)?;
                Ok::<_, LoginError>(())
            }
        })
    };
    let first = root.plugin(first, ()).await.unwrap();
    assert_eq!(first.ready().await.unwrap().state, FiberState::Active);
    assert_eq!(*slot.current().unwrap(), "first");

    let successor = || {
        let slot = slot.clone();
        FunctionPlugin::new(
            "second binding",
            move |ctx: PluginRunContext, _: Arc<()>| {
                let slot = slot.clone();
                async move { slot.bind(&ctx, "second binding", "second") }
            },
        )
    };
    assert!(root.plugin(successor(), ()).await.is_err());
    assert_eq!(*slot.current().unwrap(), "first");

    first.request_dispose();
    tokio::time::timeout(Duration::from_secs(3), cleanup_started.notified())
        .await
        .unwrap();
    assert!(matches!(
        slot.current(),
        Err(LoginError::ProviderUnavailable)
    ));
    let second = root.plugin(successor(), ()).await.unwrap();
    assert_eq!(second.ready().await.unwrap().state, FiberState::Active);
    assert_eq!(*slot.current().unwrap(), "second");

    release_cleanup.notify_one();
    assert!(first.dispose().await.unwrap().cleanup_failures.is_empty());
    assert_eq!(*slot.current().unwrap(), "second");
    assert!(second.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(matches!(
        slot.current(),
        Err(LoginError::ProviderUnavailable)
    ));
}
