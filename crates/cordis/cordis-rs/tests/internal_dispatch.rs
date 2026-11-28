use cordis_rs::{
    CallbackError, Context, DispatchError, DispatchMode, Event, EventRouting, Listener,
    ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
};

struct Session {
    mode: AtomicU8,
    appended: AtomicUsize,
}
#[derive(Clone)]
enum Change {
    Sandbox(u8),
    Other,
}
struct SessionEvent;
impl Event for SessionEvent {
    const NAME: &'static str = "session/event";
    type Args = (Arc<Session>, Change);
    type Output = ();
}
struct Caller(&'static str);
async fn scope(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "dispatch-fence",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        *out.lock().unwrap() = Some(ctx);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = saved.lock().unwrap().take().unwrap();
    (owner, scope)
}
fn session() -> Arc<Session> {
    Arc::new(Session {
        mode: AtomicU8::new(0),
        appended: AtomicUsize::new(0),
    })
}
fn append(root: &Context, session: Arc<Session>, change: Change) -> Result<(), DispatchError> {
    let (dispatch, (session, change)) = root.prepare_dispatch::<SessionEvent>(
        EventRouting::Broadcast,
        (session, change),
        DispatchMode::Emit,
    )?;
    session.appended.fetch_add(1, Ordering::SeqCst);
    if let Change::Sandbox(mode) = change {
        session.mode.store(mode, Ordering::SeqCst);
    }
    dispatch.emit_now((session, change), |_| {})
}

#[tokio::test]
async fn sandbox_fence_rejects_before_state_commit_and_can_filter_by_session_identity() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context().with_extension(Caller("session-writer"));
    let (owner, guard) = scope(&root).await;
    let owned = session();
    let busy = Arc::new(AtomicBool::new(true));
    let checks = Arc::new(AtomicUsize::new(0));
    let protected = owned.clone();
    let activity = busy.clone();
    let seen = checks.clone();
    guard
        .on_any_dispatch(ListenerOptions::global(), move |request| {
            if !request.is_event::<SessionEvent>() {
                return Ok(request);
            }
            assert_eq!(request.event_name(), "session/event");
            assert_eq!(request.mode(), DispatchMode::Emit);
            assert_eq!(
                request.context().extension::<Caller>().unwrap().0,
                "session-writer"
            );
            seen.fetch_add(1, Ordering::SeqCst);
            let (session, change) = request.args::<(Arc<Session>, Change)>().unwrap();
            if Arc::ptr_eq(session, &protected)
                && let Change::Sandbox(mode) = change
                && *mode != session.mode.load(Ordering::SeqCst)
                && activity.load(Ordering::SeqCst)
            {
                return Err(CallbackError::new("persistent terminal is active"));
            }
            Ok(request)
        })
        .unwrap();
    let notifications = Arc::new(AtomicUsize::new(0));
    let observed = notifications.clone();
    guard
        .listen::<SessionEvent>(
            ListenerOptions::global(),
            Listener::<SessionEvent>::observer_sync(move |_, (session, change)| {
                if let Change::Sandbox(mode) = change {
                    assert_eq!(session.mode.load(Ordering::SeqCst), mode);
                }
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        )
        .unwrap();
    assert!(append(&root, owned.clone(), Change::Sandbox(1)).is_err());
    assert_eq!(owned.mode.load(Ordering::SeqCst), 0);
    assert_eq!(owned.appended.load(Ordering::SeqCst), 0);
    assert_eq!(notifications.load(Ordering::SeqCst), 0);
    append(&root, owned.clone(), Change::Sandbox(0)).unwrap();
    append(&root, owned.clone(), Change::Other).unwrap();
    let other = session();
    append(&root, other.clone(), Change::Sandbox(2)).unwrap();
    assert_eq!(other.mode.load(Ordering::SeqCst), 2);
    busy.store(false, Ordering::SeqCst);
    append(&root, owned.clone(), Change::Sandbox(1)).unwrap();
    assert_eq!(owned.mode.load(Ordering::SeqCst), 1);
    assert_eq!(checks.load(Ordering::SeqCst), 5);
    assert_eq!(notifications.load(Ordering::SeqCst), 4);
    busy.store(true, Ordering::SeqCst);
    owner.dispose().await.unwrap();
    append(&root, owned.clone(), Change::Sandbox(2)).unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 5); // The owning generation removed the fence.
}

#[tokio::test]
async fn synchronous_rejection_covers_all_dispatch_entry_points_and_is_runtime_local() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, guard) = scope(&root).await;
    let observed = Arc::new(Mutex::new(Vec::new()));
    let modes = observed.clone();
    guard
        .on_any_dispatch(ListenerOptions::global(), move |request| {
            if request.is_event::<SessionEvent>() {
                modes.lock().unwrap().push(request.mode());
                return Err(CallbackError::new("veto"));
            }
            Ok(request)
        })
        .unwrap();
    let s = session();
    let args = || (s.clone(), Change::Sandbox(1));
    assert!(
        root.emit_now::<SessionEvent>(EventRouting::Broadcast, args())
            .is_err()
    );
    assert!(
        root.notify_serial::<SessionEvent>(EventRouting::Broadcast, args())
            .await
            .is_err()
    );
    assert!(
        root.emit_parallel::<SessionEvent>(EventRouting::Broadcast, args())
            .await
            .is_err()
    );
    assert!(
        root.query::<SessionEvent>(EventRouting::Broadcast, args())
            .await
            .is_err()
    );
    assert!(
        root.query_sync_with::<SessionEvent>(EventRouting::Broadcast, args(), |_| true)
            .is_err()
    );
    let terminal = Arc::new(AtomicBool::new(false));
    let ran = terminal.clone();
    assert!(
        root.waterfall::<SessionEvent, _, _>(EventRouting::Broadcast, args(), move |_| {
            let ran = ran.clone();
            async move {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .is_err()
    );
    assert!(!terminal.load(Ordering::SeqCst));
    assert_eq!(
        *observed.lock().unwrap(),
        [
            DispatchMode::Emit,
            DispatchMode::NotifySerial,
            DispatchMode::Parallel,
            DispatchMode::Serial,
            DispatchMode::Bail,
            DispatchMode::Waterfall
        ]
    );
    let other = Runtime::new(tokio::runtime::Handle::current());
    append(&other.context(), s.clone(), Change::Sandbox(1)).unwrap();
    assert_eq!(s.mode.load(Ordering::SeqCst), 1);
    owner.dispose().await.unwrap();
}
