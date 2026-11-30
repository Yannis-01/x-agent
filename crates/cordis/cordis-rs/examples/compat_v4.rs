//! Normalized scenarios shared with the pinned TypeScript oracle.
use cordis_rs::{
    BailValue, Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin,
    Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "oracle.notice";
    type Args = ();
    type Output = ();
}
struct Bool;
impl Event for Bool {
    const NAME: &'static str = "oracle.bool";
    type Args = ();
    type Output = bool;
}
struct Number;
impl Event for Number {
    const NAME: &'static str = "oracle.number";
    type Args = ();
    type Output = i64;
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let order = Arc::new(Mutex::new(Vec::new()));
    let output = order.clone();
    let plugin = FunctionPlugin::new("oracle", move |scope: PluginRunContext, _: Arc<()>| {
        let output = output.clone();
        async move {
            for (value, options) in [
                (1, ListenerOptions::global()),
                (2, ListenerOptions::global().prepend()),
                (3, ListenerOptions::global().once()),
            ] {
                let output = output.clone();
                scope
                    .on::<Notice>(
                        Listener::observer_sync(move |_, ()| {
                            output.lock().unwrap().push(value);
                            Ok(())
                        })
                        .options(options),
                    )
                    .unwrap();
            }
            for value in [false, true] {
                scope
                    .on::<Bool>(
                        Listener::responder_sync(move |_, ()| Ok(Some(value)))
                            .options(ListenerOptions::global()),
                    )
                    .unwrap();
            }
            for value in [0, 1] {
                scope
                    .on::<Number>(
                        Listener::responder_sync(move |_, ()| Ok(Some(value)))
                            .options(ListenerOptions::global()),
                    )
                    .unwrap();
            }
            Ok::<_, Infallible>(())
        }
    });
    let host = runtime.context();
    let handle = host
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let adapter = host.clone();
    adapter
        .with_event_routing(EventRouting::GlobalOnly)
        .emit::<Notice>(())
        .unwrap();
    let first = order.lock().unwrap().clone();
    order.lock().unwrap().clear();
    adapter
        .with_event_routing(EventRouting::GlobalOnly)
        .emit::<Notice>(())
        .unwrap();
    let second = order.lock().unwrap().clone();
    let result = serde_json::json!({
        "false_continues":!false.is_bailed(), "null_continues":!Option::<bool>::None.is_bailed(),
        "zero_bails":0_i64.is_bailed(),"empty_bails":"".is_bailed(),"nan_bails":f64::NAN.is_bailed(),
        "prepend_once_first":first,"prepend_once_second":second,
        "serial_bool":adapter.with_event_routing(EventRouting::GlobalOnly).serial::<Bool>(()).await.unwrap(),
        "serial_zero":adapter.with_event_routing(EventRouting::GlobalOnly).serial::<Number>(()).await.unwrap(),
        "sync_bail_zero":adapter.with_event_routing(EventRouting::GlobalOnly).bail::<Number>(()).unwrap().into_value().unwrap()
    });
    handle.dispose().await.unwrap();
    println!("{result}");
}
