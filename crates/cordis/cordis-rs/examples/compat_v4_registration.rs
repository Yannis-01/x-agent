use cordis_rs::{
    CallbackError, Event, EventRouting, Listener, ListenerOptions, PluginRunContext,
    PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "checked.registration.notice";
    type Args = ();
    type Output = ();
}
struct Rejected;
impl Event for Rejected {
    const NAME: &'static str = "checked.registration.rejected";
    type Args = ();
    type Output = ();
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let names = Arc::new(Mutex::new(Vec::new()));
    let recorded = names.clone();
    let guard = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "registration-guard",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let recorded = recorded.clone();
                        async move {
                            scope
                                .on_any_listen(ListenerOptions::global(), move |request| {
                                    recorded.lock().unwrap().push(request.event_name());
                                    if request.is_event::<Rejected>() {
                                        return Err(CallbackError::new(
                                            "fixture registration rejected",
                                        ));
                                    }
                                    let options = request.options().prepend();
                                    Ok(request.with_options(options))
                                })
                                .unwrap();
                            Ok::<_, Infallible>(())
                        }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let order = Arc::new(Mutex::new(Vec::new()));
    let ordered = order.clone();
    let rejected = Arc::new(Mutex::new(false));
    let denied = rejected.clone();
    let target = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "registration-target",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let (ordered, denied) = (ordered.clone(), denied.clone());
                        async move {
                            for value in [1, 2] {
                                let ordered = ordered.clone();
                                scope
                                    .listen::<Notice>(
                                        ListenerOptions::global(),
                                        Listener::observer_sync(move |_, ()| {
                                            ordered.lock().unwrap().push(value);
                                            Ok(())
                                        }),
                                    )
                                    .unwrap();
                            }
                            *denied.lock().unwrap() = scope
                                .listen::<Rejected>(
                                    ListenerOptions::global(),
                                    Listener::observer_sync(|_, ()| Ok(())),
                                )
                                .is_err();
                            Ok::<_, Infallible>(())
                        }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    root.emit_now::<Notice>(EventRouting::Broadcast, ())
        .unwrap();
    let absent = root
        .select::<Rejected>(EventRouting::Broadcast)
        .unwrap()
        .is_empty();
    target.dispose().await.unwrap();
    guard.dispose().await.unwrap();
    println!(
        "{}",
        serde_json::json!({"registration_checked_order":*order.lock().unwrap(),"registration_checked_names":*names.lock().unwrap(),"registration_rejected":*rejected.lock().unwrap(),"registration_rejected_absent":absent})
    );
}
