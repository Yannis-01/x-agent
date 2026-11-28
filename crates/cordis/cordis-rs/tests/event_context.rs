use cordis_rs::{
    Context, Event, EventRouting, FiberHandle, InjectSpec, Listener, ListenerContext,
    ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, Service, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

struct Ping;
impl Event for Ping {
    const NAME: &'static str = "event-context.ping";
    type Args = u32;
    type Output = u32;
}
struct Store;
impl Service for Store {
    const NAME: &'static str = "event-context.store";
}

async fn scope(context: Context, inject: InjectSpec) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let owner = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("scope", move |scope: PluginRunContext, _: Arc<()>| {
                    *output.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                })
                .inject(inject),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = saved.lock().unwrap().take().unwrap();
    (owner, scope)
}

fn inspect(context: ListenerContext, seen: &Mutex<Vec<ListenerContext>>) {
    assert_eq!(
        *context
            .caller_context()
            .unwrap()
            .extension::<String>()
            .unwrap(),
        "caller"
    );
    assert_eq!(
        *context
            .registration_context()
            .unwrap()
            .extension::<String>()
            .unwrap(),
        "registered"
    );
    seen.lock().unwrap().push(context);
}

#[tokio::test]
async fn every_role_receives_caller_and_exact_registration_view_without_pinning_the_claim() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone(), InjectSpec::none()).await;
    let scope = scope.with_extension(String::from("registered"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(move |context, _| {
                inspect(context, &log);
                Ok(())
            }),
        )
        .unwrap();
    let log = seen.clone();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer(move |context, _| {
                inspect(context, &log);
                async { Ok(()) }
            }),
        )
        .unwrap();
    let log = seen.clone();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::responder_sync(move |context, _| {
                inspect(context, &log);
                Ok(None)
            }),
        )
        .unwrap();
    let log = seen.clone();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::responder(move |context, value| {
                inspect(context, &log);
                async move { Ok(Some(value)) }
            }),
        )
        .unwrap();
    let log = seen.clone();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::mapper(move |context, value| {
                inspect(context, &log);
                async move { Ok(value + 1) }
            }),
        )
        .unwrap();
    let log = seen.clone();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::around(move |context, value, next| {
                inspect(context, &log);
                Box::pin(async move { next.run(value).await })
            }),
        )
        .unwrap();
    let caller = root.with_extension(String::from("caller"));
    caller
        .select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .emit_now(1, |_| {})
        .unwrap();
    caller
        .notify_serial::<Ping>(EventRouting::Broadcast, 1)
        .await
        .unwrap();
    caller
        .select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .emit_parallel(1)
        .await
        .unwrap();
    caller
        .query_sync_with::<Ping>(EventRouting::Broadcast, 1, |_| true)
        .unwrap();
    assert_eq!(
        caller
            .query::<Ping>(EventRouting::Broadcast, 1)
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        caller
            .select::<Ping>(EventRouting::Broadcast)
            .unwrap()
            .waterfall(1, |v| async move { Ok(v) })
            .await
            .unwrap(),
        2
    );
    assert_eq!(seen.lock().unwrap().len(), 11);
    tokio::time::timeout(Duration::from_secs(2), owner.retire())
        .await
        .unwrap()
        .unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(ListenerContext::is_cancelled)
    );
}

#[tokio::test]
async fn filtering_uses_derived_extensions_and_preserves_the_snapshot_caller() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone(), InjectSpec::none()).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    for tenant in [1_u32, 2] {
        let output = seen.clone();
        target
            .with_extension(tenant)
            .listen::<Ping>(
                ListenerOptions::global(),
                Listener::observer_sync(move |context, _| {
                    output.lock().unwrap().push((
                        tenant,
                        *context
                            .caller_context()
                            .unwrap()
                            .extension::<u32>()
                            .unwrap(),
                    ));
                    Ok(())
                }),
            )
            .unwrap();
    }
    let snapshot = root
        .with_extension(17_u32)
        .select::<Ping>(EventRouting::Broadcast)
        .unwrap();
    let selected = snapshot
        .filter(|info| {
            let context = info.context().unwrap();
            assert_eq!(context.fiber().unwrap().id(), owner.id());
            assert_eq!(
                context
                    .select::<Ping>(EventRouting::Broadcast)
                    .unwrap()
                    .len(),
                2
            );
            *context.extension::<u32>().unwrap() == 2
        })
        .unwrap();
    selected.notify_serial(0).await.unwrap();
    root.with_extension(99_u32)
        .notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), [(2, 17), (1, 99), (2, 99)]);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn saved_caller_context_cannot_reopen_a_stopped_consumers_service_access() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, provider_scope) = scope(root.clone(), InjectSpec::none()).await;
    provider_scope.publish(Arc::new(Store)).unwrap();
    let (consumer, consumer_scope) =
        scope(root.clone(), InjectSpec::none().require::<Store>()).await;
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    provider_scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(move |context, _| {
                *output.lock().unwrap() = Some(context.caller_context().unwrap().clone());
                Ok(())
            }),
        )
        .unwrap();
    consumer_scope
        .context()
        .notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    let caller = saved.lock().unwrap().take().unwrap();
    let reference = caller.service_ref::<Store>().unwrap();
    reference.call(|_, _| ()).unwrap();
    consumer.dispose().await.unwrap();
    assert!(reference.call(|_, _| ()).is_err());
    assert!(caller.service_ref::<Store>().is_err());
    assert!(root.service_ref::<Store>().unwrap().call(|_, _| ()).is_ok());
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn listener_metadata_does_not_hold_the_runtime_or_restore_expired_access() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone(), InjectSpec::none()).await;
    target
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    let info = root
        .select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .listeners()
        .next()
        .unwrap();
    assert!(info.context().is_some());
    owner.dispose().await.unwrap();
    drop(target);
    drop(owner);
    drop(root);
    drop(runtime);
    assert!(info.context().is_none());
}
