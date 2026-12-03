use super::*;
use cordis_plugin_sdk::{EventNamespace, FiberHandle, Runtime, sdk::FunctionPlugin};
use identity_and_credentials_contracts::platform_login::LoginStatus;
use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

async fn mount_test_listener(
    root: &Context,
    name: &'static str,
    namespace: Option<EventNamespace>,
    listener: Listener<CommandRequestEvent>,
) -> (FiberHandle, FiberId) {
    let owner = Arc::new(OnceLock::new());
    let observed = owner.clone();
    let plugin = FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| {
        let observed = observed.clone();
        let listener = listener.clone();
        async move {
            let owner = ctx.context().view().owner().unwrap();
            let registration = match namespace {
                Some(namespace) => ctx.with_event_namespace(namespace).unwrap(),
                None => ctx,
            };
            registration.on(listener).map_err(io::Error::other)?;
            observed.set(owner).unwrap();
            Ok::<_, io::Error>(())
        }
    });
    let fiber = root.plugin(plugin, ()).await.unwrap();
    let owner = *owner.get().unwrap();
    (fiber, owner)
}

/// UT for private command listener selection.
///
/// # Brief
/// Verify default-namespace listeners cannot answer; require exactly one
/// listener owned by the expected interface generation before sending requests.
#[tokio::test]
async fn ut_command_reply_uses_only_the_bound_interface_listener() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let namespace = root.new_event_namespace();
    let calls = Arc::new(AtomicUsize::new(0));
    let requests = calls.clone();
    let listener = Listener::<CommandRequestEvent>::around(move |_, _, _| {
        requests.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(Ok(PlatformLoginCommandResult::Status(LoginStatus {
                provider_available: true,
                session: None,
            })))
        })
    });
    let (trusted, owner) =
        mount_test_listener(&root, "bound-endpoint", Some(namespace), listener.clone()).await;
    let (public, other_owner) =
        mount_test_listener(&root, "public-endpoint", None, listener.clone()).await;
    let context = root.with_event_namespace(namespace).unwrap();
    let client = PlatformLoginCommandClient {
        context: context.clone(),
        owner,
    };
    assert!(matches!(
        client.request(PlatformLoginCommand::Status).await,
        Ok(PlatformLoginCommandResult::Status(LoginStatus {
            provider_available: true,
            session: None
        }))
    ));
    let wrong_owner = PlatformLoginCommandClient {
        context,
        owner: other_owner,
    };
    assert!(matches!(
        wrong_owner.request(PlatformLoginCommand::Status).await,
        Err(LoginError::ProviderUnavailable)
    ));

    let (second, _) =
        mount_test_listener(&root, "duplicate-endpoint", Some(namespace), listener).await;
    assert!(matches!(
        client.request(PlatformLoginCommand::Status).await,
        Err(LoginError::ProviderUnavailable)
    ));
    second.dispose().await.unwrap();
    trusted.dispose().await.unwrap();
    assert!(matches!(
        client.request(PlatformLoginCommand::Status).await,
        Err(LoginError::ProviderUnavailable)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    public.dispose().await.unwrap();
}

/// UT for an interrupted event wait.
///
/// # Brief
/// Drop the typed request while the listener is pending and observe abandonment
/// before disposing either generation.
#[tokio::test]
async fn ut_dropped_command_wait_notifies_the_listener() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let namespace = root.new_event_namespace();
    let entered = Arc::new(Notify::new());
    let abandoned = Arc::new(Notify::new());
    let entry_notice = entered.clone();
    let exit_notice = abandoned.clone();
    let listener = Listener::<CommandRequestEvent>::around(move |_, mut request, _| {
        let entry_notice = entry_notice.clone();
        let exit_notice = exit_notice.clone();
        Box::pin(async move {
            entry_notice.notify_one();
            assert!(request.abandoned.changed().await.is_err());
            exit_notice.notify_one();
            Ok(Err(LoginError::ProviderUnavailable))
        })
    });
    let (trusted, owner) =
        mount_test_listener(&root, "pending-endpoint", Some(namespace), listener).await;
    let client = PlatformLoginCommandClient {
        context: root.with_event_namespace(namespace).unwrap(),
        owner,
    };
    let mut request = Box::pin(client.request(PlatformLoginCommand::Status));
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            _ = entered.notified() => {}
            _ = &mut request => panic!("request completed before abandonment"),
        }
    })
    .await
    .unwrap();
    drop(request);
    tokio::time::timeout(Duration::from_secs(2), abandoned.notified())
        .await
        .unwrap();
    trusted.dispose().await.unwrap();
}
