use super::*;

fn notice(event_id: &str, category: &str, state: &str) -> InboxNotification {
    InboxNotification {
        notification_id: "private-notification".into(),
        event_id: event_id.into(),
        session_id: Some("private-session".into()),
        turn_id: Some("private-turn".into()),
        category: category.into(),
        state: state.into(),
        occurred_at: "private-time".into(),
        resource_version: 3,
        severity: "private-severity",
        title: "private-title",
        suggested_action: "private-action",
    }
}

#[test]
fn only_canonical_desktop_categories_can_present_fixed_redacted_text() {
    let temp = tempfile::tempdir().unwrap();
    let mut dispatch = Dispatcher::open(temp.path()).unwrap();
    for (index, category) in [
        "approval",
        "turn_failure",
        "plugin_failure",
        "backup_failure",
        "security",
        "maintenance",
    ]
    .into_iter()
    .enumerate()
    {
        let entry = notice(&format!("private-event-{index}"), category, "pending");
        assert!(
            dispatch
                .try_deliver(&entry, 42, |message| {
                    assert!(!message.title().contains("private-"));
                    assert!(!message.body().contains("private-"));
                    Ok(())
                })
                .unwrap()
        );
    }
    for category in [
        "plugin_upgrade",
        "plugin_rollback",
        "plugin_disable",
        "session_deleted",
        "unknown",
        "token",
    ] {
        assert!(
            !dispatch
                .try_deliver(&notice("notice", category, "pending"), 42, |_| panic!(
                    "non-system notice"
                ))
                .unwrap()
        );
    }
    assert!(
        !dispatch
            .try_deliver(
                &notice("notice", "approval", "acknowledged"),
                42,
                |_| panic!("acknowledged notice")
            )
            .unwrap()
    );
}

#[test]
fn primary_storage_incident_uses_fixed_p1_text() {
    let mut entry = notice("maintenance-event", "maintenance", "pending");
    entry.severity = "p1";
    let message = DesktopNotice::from_entry(&entry).unwrap();
    assert_eq!(message.title(), "CodeAgent P1 主存储异常");
    assert_eq!(
        message.body(),
        "服务已进入只读维护。检查本机存储和备份，再重启服务进入恢复流程。"
    );
}

#[test]
fn emergency_plugin_revocation_uses_fixed_p0_text() {
    let mut entry = notice("private-event", "security", "pending");
    entry.severity = "p0";
    let message = DesktopNotice::from_entry(&entry).unwrap();
    assert_eq!(message.title(), "CodeAgent P0 插件紧急撤销");
    assert_eq!(
        message.body(),
        "受影响签名版本已停止接纳调用。请检查插件状态和未确认的调用结果。"
    );
}

#[test]
fn a_failed_and_reopened_delivery_cannot_repeat_the_same_event() {
    let temp = tempfile::tempdir().unwrap();
    let mut dispatch = Dispatcher::open(temp.path()).unwrap();
    let entry = notice("maintenance-event", "maintenance", "pending");
    assert!(
        dispatch
            .try_deliver(&entry, 42, |_| Err(io::Error::from(
                io::ErrorKind::NotConnected
            )))
            .unwrap()
    );
    let status = read_status(temp.path()).unwrap().unwrap();
    assert_eq!(status.state, DesktopDeliveryState::Unavailable);
    assert_eq!(status.occurred_at, 42);
    let data = std::fs::read_to_string(temp.path().join(JOURNAL_FILE)).unwrap();
    assert!(!data.contains("maintenance-event"));
    let mut dispatch = Dispatcher::open(temp.path()).unwrap();
    assert!(
        !dispatch
            .try_deliver(&entry, 100, |_| panic!("same event repeated"))
            .unwrap()
    );
    assert!(
        dispatch
            .try_deliver(&notice("new-event", "security", "pending"), 100, |_| Ok(()))
            .unwrap()
    );
    assert_eq!(
        read_status(temp.path()).unwrap().unwrap().state,
        DesktopDeliveryState::Submitted
    );
}

#[test]
fn disk_failure_refuses_unrecorded_delivery_and_can_retry_after_repair() {
    let temp = tempfile::tempdir().unwrap();
    let mut dispatch = Dispatcher::open(temp.path()).unwrap();
    let entry = notice("approval-event", "approval", "pending");
    let sidecar = temp.path().join(JOURNAL_FILE);
    std::fs::create_dir(&sidecar).unwrap();
    assert!(
        dispatch
            .try_deliver(&entry, 42, |_| panic!("delivery before durable claim"))
            .is_err()
    );
    std::fs::remove_dir(&sidecar).unwrap();
    assert!(dispatch.try_deliver(&entry, 42, |_| Ok(())).unwrap());
}

#[test]
fn a_crash_after_recording_the_pending_system_call_leaves_a_terminal_diagnostic() {
    let temp = tempfile::tempdir().unwrap();
    let entry = notice("interrupted-event", "approval", "pending");
    let mut dispatcher = Dispatcher::open(temp.path()).unwrap();
    let interruption = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = dispatcher.try_deliver(&entry, 42, |_| {
            assert_eq!(
                read_status(temp.path()).unwrap().unwrap().state,
                DesktopDeliveryState::Submitting
            );
            panic!("simulated process stop");
        });
    }));
    assert!(interruption.is_err());
    let mut dispatcher = Dispatcher::open(temp.path()).unwrap();
    assert_eq!(
        read_status(temp.path()).unwrap().unwrap().state,
        DesktopDeliveryState::Interrupted
    );
    assert!(
        !dispatcher
            .try_deliver(&entry, 43, |_| panic!("reopen must not repeat the trace"))
            .unwrap()
    );
}

#[tokio::test]
async fn stop_signal_wakes_the_delivery_loop_without_waiting_for_another_poll() {
    let temp = tempfile::tempdir().unwrap();
    let (send, receive) = watch::channel(false);
    let source: MaintenanceSource = Arc::new(move || {
        send.send_replace(true);
        Ok(None)
    });
    tokio::time::timeout(
        Duration::from_secs(1),
        run(temp.path().to_path_buf(), None, Some(source), receive),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(read_status(temp.path()).unwrap().is_none());
}

#[tokio::test]
async fn running_delivery_recovers_from_a_blocked_journal_open_and_claim() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let sidecar = temp.path().join(JOURNAL_FILE);
    std::fs::create_dir(&sidecar).unwrap();
    let (stop, shutdown) = watch::channel(false);
    let (polled, mut polls) = watch::channel(0_usize);
    let steps = Arc::new(tokio::sync::Semaphore::new(0));
    let first_claim = std::sync::atomic::AtomicBool::new(true);
    let source: MaintenanceSource = Arc::new({
        let sidecar = sidecar.clone();
        move || {
            if first_claim.swap(false, Ordering::Relaxed) {
                std::fs::create_dir(&sidecar).unwrap();
            }
            Ok(Some(notice("blocked-event", "maintenance", "pending")))
        }
    });
    let submissions = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn(run_with_delivery(
        temp.path().to_path_buf(),
        None,
        Some(source),
        shutdown,
        poll_gate(polled, steps.clone()),
        {
            let submissions = Arc::clone(&submissions);
            move |_, _| {
                submissions.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        },
    ));

    wait_for_poll(&mut polls, 1).await;
    assert!(!task.is_finished());
    std::fs::remove_dir(&sidecar).unwrap();
    steps.add_permits(1);
    wait_for_poll(&mut polls, 2).await;
    assert!(!task.is_finished());
    assert_eq!(submissions.load(Ordering::Relaxed), 0);
    std::fs::remove_dir(&sidecar).unwrap();
    steps.add_permits(1);
    wait_for_poll(&mut polls, 3).await;
    assert_eq!(
        read_status(temp.path()).unwrap().unwrap().state,
        DesktopDeliveryState::Submitted
    );
    stop.send_replace(true);
    task.await.unwrap().unwrap();
    assert_eq!(submissions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn running_delivery_recovers_from_a_post_submission_write_failure_without_repeating() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let sidecar = temp.path().join(JOURNAL_FILE);
    let saved = temp.path().join("journal-before-completion");
    let (stop, shutdown) = watch::channel(false);
    let (polled, mut polls) = watch::channel(0_usize);
    let steps = Arc::new(tokio::sync::Semaphore::new(0));
    let source: MaintenanceSource =
        Arc::new(|| Ok(Some(notice("submitted-event", "maintenance", "pending"))));
    let submissions = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn(run_with_delivery(
        temp.path().to_path_buf(),
        None,
        Some(source),
        shutdown,
        poll_gate(polled, steps.clone()),
        {
            let (sidecar, saved) = (sidecar.clone(), saved.clone());
            let submissions = Arc::clone(&submissions);
            move |_, _| {
                assert_eq!(submissions.fetch_add(1, Ordering::Relaxed), 0);
                std::fs::rename(&sidecar, &saved).unwrap();
                std::fs::create_dir(&sidecar).unwrap();
                Ok(())
            }
        },
    ));
    wait_for_poll(&mut polls, 1).await;
    assert!(!task.is_finished());
    std::fs::remove_dir(&sidecar).unwrap();
    std::fs::rename(&saved, &sidecar).unwrap();
    steps.add_permits(1);
    wait_for_poll(&mut polls, 2).await;
    assert_eq!(
        read_status(temp.path()).unwrap().unwrap().state,
        DesktopDeliveryState::Interrupted
    );
    stop.send_replace(true);
    task.await.unwrap().unwrap();
    assert_eq!(submissions.load(Ordering::Relaxed), 1);
}

fn poll_gate(
    polled: watch::Sender<usize>,
    steps: Arc<tokio::sync::Semaphore>,
) -> impl Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    move || {
        polled.send_modify(|count| *count += 1);
        let steps = Arc::clone(&steps);
        Box::pin(async move { steps.acquire_owned().await.unwrap().forget() })
    }
}

async fn wait_for_poll(polls: &mut watch::Receiver<usize>, minimum: usize) {
    tokio::time::timeout(
        Duration::from_secs(5),
        polls.wait_for(|count| *count >= minimum),
    )
    .await
    .unwrap()
    .unwrap();
}

#[test]
fn transient_source_failure_can_read_again_and_deliver_only_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let mut dispatcher = Dispatcher::open(temp.path()).unwrap();
    let calls = AtomicUsize::new(0);
    let source: MaintenanceSource = Arc::new(move || {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(io::Error::other("private diagnostic must not be reported"));
        }
        Ok(Some(notice("maintenance-event", "maintenance", "pending")))
    });
    assert!(
        dispatcher
            .poll(None, Some(&source), |_| panic!("no source"))
            .unwrap()
    );
    assert!(read_status(temp.path()).unwrap().is_none());
    assert!(!dispatcher.poll(None, Some(&source), |_| Ok(())).unwrap());
    assert_eq!(
        read_status(temp.path()).unwrap().unwrap().state,
        DesktopDeliveryState::Submitted
    );
    assert!(
        !dispatcher
            .poll(None, Some(&source), |_| panic!(
                "a repeated poll must not display again"
            ))
            .unwrap()
    );
}

#[test]
fn a_failed_inbox_read_releases_the_scan_cursor() {
    let temp = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let mut dispatcher = Dispatcher::open(temp.path()).unwrap();
    dispatcher.after = Some(String::new());
    assert!(
        dispatcher
            .poll(Some(&store), None, |_| panic!("empty inbox"))
            .unwrap()
    );
    assert!(dispatcher.after.is_none());
    assert!(
        !dispatcher
            .poll(Some(&store), None, |_| panic!("empty inbox"))
            .unwrap()
    );
}
