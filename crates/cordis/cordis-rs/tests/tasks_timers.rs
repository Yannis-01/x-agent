use cordis_rs::{PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin, timer::Timer};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

async fn mount_timer() -> (cordis_rs::FiberHandle, Timer, PluginRunContext) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(Mutex::new(None));
    let export = captured.clone();
    let plugin = FunctionPlugin::new("timers", move |ctx: PluginRunContext, _: Arc<()>| {
        *export.lock().unwrap() = Some(ctx);
        async { Ok::<_, Infallible>(()) }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let context = captured.lock().unwrap().take().unwrap();
    (fiber, context.timer(), context)
}

#[tokio::test(start_paused = true)]
async fn timeout_and_interval_stop_after_disposal_and_sleep_reports_unload() {
    let (fiber, timer, ctx) = mount_timer().await;
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    let timeout = timer
        .timeout(Duration::from_secs(2), move || async move {
            counter.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    timeout.join().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let counter = count.clone();
    let interval = timer
        .interval(Duration::from_secs(1), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            std::future::ready(())
        })
        .unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    interval.dispose().await.unwrap();
    tokio::time::advance(Duration::from_secs(10)).await;
    tokio::task::yield_now().await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(timer.interval(Duration::ZERO, || async {}).is_err());
    let pending_timer = timer.clone();
    let sleep = tokio::spawn(async move { pending_timer.sleep(Duration::from_secs(100)).await });
    tokio::task::yield_now().await;
    fiber.dispose().await.unwrap();
    assert!(sleep.await.unwrap().is_err());
    assert!(ctx.timer().timeout(Duration::ZERO, || async {}).is_err());
}

#[tokio::test(start_paused = true)]
async fn debounce_keeps_latest_arguments_and_disposal_cancels_trailing_work() {
    let (fiber, timer, _) = mount_timer().await;
    let values = Arc::new(Mutex::new(Vec::new()));
    let output = values.clone();
    let scheduled = timer
        .debounce(Duration::from_secs(1), move |value: u32| {
            output.lock().unwrap().push(value);
            std::future::ready(())
        })
        .unwrap();
    assert!(scheduled.call(1));
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(500)).await;
    assert!(scheduled.call(2));
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::task::yield_now().await;
    assert!(values.lock().unwrap().is_empty());
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![2]);
    assert!(scheduled.call(3));
    tokio::task::yield_now().await;
    scheduled.dispose().await.unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![2]);
    assert!(!scheduled.call(4));
    fiber.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn throttle_has_leading_and_latest_trailing_calls_without_stale_ticks() {
    let (fiber, timer, _) = mount_timer().await;
    let values = Arc::new(Mutex::new(Vec::new()));
    let output = values.clone();
    let scheduled = timer
        .throttle(Duration::from_secs(1), false, move |value: u32| {
            output.lock().unwrap().push(value);
            std::future::ready(())
        })
        .unwrap();
    scheduled.call(1);
    tokio::task::yield_now().await;
    scheduled.call(2);
    scheduled.call(3);
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1]);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1, 3]);
    fiber.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn throttle_preserves_first_arguments_before_worker_is_polled() {
    let (fiber, timer, _) = mount_timer().await;
    let values = Arc::new(Mutex::new(Vec::new()));
    let output = values.clone();
    let scheduled = timer
        .throttle(Duration::from_secs(1), false, move |value: u32| {
            output.lock().unwrap().push(value);
            std::future::ready(())
        })
        .unwrap();
    scheduled.call(1);
    scheduled.call(2);
    scheduled.call(3);
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1]);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1, 3]);
    fiber.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn timer_deadlines_start_at_registration_and_no_trailing_discards_burst() {
    let (fiber, timer, _) = mount_timer().await;
    let count = Arc::new(AtomicUsize::new(0));
    let output = count.clone();
    let task = timer
        .timeout(Duration::from_secs(1), move || async move {
            output.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(task.is_finished());
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let values = Arc::new(Mutex::new(Vec::new()));
    let output = values.clone();
    let scheduled = timer
        .throttle(Duration::from_secs(1), true, move |value: u32| {
            output.lock().unwrap().push(value);
            std::future::ready(())
        })
        .unwrap();
    scheduled.call(1);
    scheduled.call(2);
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1]);
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1]);
    scheduled.call(3);
    tokio::task::yield_now().await;
    assert_eq!(*values.lock().unwrap(), vec![1, 3]);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn unrepresentable_deadlines_are_errors_and_do_not_poison_scheduling() {
    use cordis_rs::timer::TimerError;
    let (fiber, timer, _) = mount_timer().await;
    assert!(matches!(
        timer.timeout(Duration::MAX, || async {}),
        Err(TimerError::InvalidDuration)
    ));
    assert!(matches!(
        timer.interval(Duration::MAX, || async {}),
        Err(TimerError::InvalidDuration)
    ));
    assert!(matches!(
        timer.debounce::<usize, _, _>(Duration::MAX, |_| async {}),
        Err(TimerError::InvalidDuration)
    ));
    assert!(matches!(
        timer.throttle::<usize, _, _>(Duration::MAX, false, |_| async {}),
        Err(TimerError::InvalidDuration)
    ));
    timer
        .timeout(Duration::ZERO, || async {})
        .unwrap()
        .join()
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn slow_throttle_callback_preserves_an_expired_trailing_call_before_the_next_window() {
    let (fiber, timer, _) = mount_timer().await;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let throttle = timer
        .throttle(Duration::from_millis(10), false, move |value| {
            let gate = gate.clone();
            let send = send.clone();
            async move {
                send.send(value).unwrap();
                if value == 1 {
                    gate.notified().await;
                }
            }
        })
        .unwrap();
    assert!(throttle.call(1));
    assert_eq!(receive.recv().await, Some(1));
    assert!(throttle.call(2));
    tokio::time::advance(Duration::from_millis(11)).await;
    assert!(throttle.call(3));
    release.notify_one();
    let rest = tokio::time::timeout(Duration::from_secs(2), async {
        [receive.recv().await.unwrap(), receive.recv().await.unwrap()]
    })
    .await
    .unwrap();
    assert_eq!(rest, [2, 3]);
    throttle.dispose().await.unwrap();
    fiber.dispose().await.unwrap();
}
