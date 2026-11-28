//! A policy may return its input with changes, never a request retained from another call.
use cordis_rs::{
    CallbackError, DispatchCheckError, DispatchError, Event, EventRouting, Listener,
    ListenerOptions, ListenerRegistrationError, PluginRunContext, PreparedPlugin, ResourceError,
    Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
struct Ping;
impl Event for Ping {
    const NAME: &'static str = "request-identity.ping";
    type Args = u32;
    type Output = u32;
}
async fn scope(runtime: &Runtime) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let output = Arc::new(Mutex::new(None));
    let exported = output.clone();
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "request-identity",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        *exported.lock().unwrap() = Some(scope);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = output.lock().unwrap().take().unwrap();
    (owner, scope)
}
#[tokio::test]
async fn a_listener_check_cannot_return_a_registration_from_an_earlier_call() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = scope(&runtime).await;
    let retained = Mutex::new(None);
    scope
        .on_listen::<Ping, _>(ListenerOptions::global(), move |request| {
            let mut retained = retained.lock().unwrap();
            if let Some(previous) = retained.take() {
                return Ok(previous);
            }
            *retained = Some(request);
            Err(CallbackError::new("hold first registration"))
        })
        .unwrap();
    let first = scope.with_extension(1u32);
    let second = scope.with_extension(2u32);
    assert!(
        first
            .listen::<Ping>(
                ListenerOptions::global(),
                Listener::observer_sync(|_, _| Ok(()))
            )
            .is_err()
    );
    let error = second
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        ResourceError::ListenerPolicy(ListenerRegistrationError::WrongRequest)
    ));
    assert!(
        runtime
            .context()
            .select::<Ping>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn a_dispatch_check_cannot_return_arguments_and_mode_from_an_earlier_request() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = scope(&runtime).await;
    let retained = Mutex::new(None);
    scope
        .on_dispatch::<Ping, _>(ListenerOptions::global(), move |request| {
            let mut retained = retained.lock().unwrap();
            if let Some(previous) = retained.take() {
                return Ok(previous);
            }
            *retained = Some(request);
            Err(CallbackError::new("hold first dispatch"))
        })
        .unwrap();
    assert!(
        runtime
            .context()
            .notify_serial::<Ping>(EventRouting::Broadcast, 1)
            .await
            .is_err()
    );
    let error = runtime
        .context()
        .query::<Ping>(EventRouting::Broadcast, 2)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        DispatchError::Check {
            reason: DispatchCheckError::WrongRequest,
            ..
        }
    ));
    owner.dispose().await.unwrap();
}
