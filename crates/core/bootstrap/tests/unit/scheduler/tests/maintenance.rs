//! 验证人工维护排空与进程停机相互独立。

use super::*;
use tokio::sync::Notify;

#[derive(Clone, Default)]
struct ControlledProvider {
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    finish_first: Arc<Notify>,
}

impl KernelModelProvider for ControlledProvider {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        if self.calls.fetch_add(1, Ordering::AcqRel) == 0 {
            self.entered.notify_one();
            self.finish_first.notified().await;
        }
        Ok(ModelReply {
            action: ModelAction::Final("完成".into()),
            usage: ModelUsage::default(),
        })
    }
}

fn launch(
    state: &ServerState,
    provider: ControlledProvider,
    drain_timeout: Duration,
) -> (watch::Sender<bool>, tokio::task::JoinHandle<io::Result<()>>) {
    let state = state.clone();
    let (stop, signal) = watch::channel(false);
    let mut settings = SchedulerSettings::from(&Profile::default().runtime);
    settings.drain_timeout = drain_timeout;
    let task = tokio::spawn(async move {
        TurnScheduler::new(provider, TextGate)
            .run(state, settings, signal)
            .await
    });
    (stop, task)
}

#[tokio::test]
async fn maintenance_drains_in_flight_and_resumes_queue_without_restarting_scheduler() {
    let mut state = setup(&["已开始的任务", "下一项"]).await;
    let control = MaintenanceDispatch::new();
    state.maintenance_dispatch = Some(control.clone());
    let provider = ControlledProvider::default();
    let (stop, task) = launch(&state, provider.clone(), Duration::from_secs(2));
    timeout(Duration::from_secs(2), provider.entered.notified())
        .await
        .unwrap();
    let mut drained = control.begin_drain().unwrap();
    assert!(
        timeout(Duration::from_millis(60), &mut drained)
            .await
            .is_err()
    );
    assert_eq!(
        control.resume().await.unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    provider.finish_first.notify_one();
    timeout(Duration::from_secs(2), drained)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    wait_state(&state, FIRST, TurnState::Completed).await;
    sleep(DISCOVERY_INTERVAL * 2).await;
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert!(!task.is_finished());
    control.resume().await.unwrap();
    wait_state(&state, SECOND, TurnState::Completed).await;
    assert_eq!(provider.calls.load(Ordering::Acquire), 2);
    stop.send(true).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn maintenance_timeout_persists_suspension_without_restarting_it_on_exit() {
    let mut state = setup(&["等待中的任务", "下一项"]).await;
    let control = MaintenanceDispatch::new();
    state.maintenance_dispatch = Some(control.clone());
    let provider = ControlledProvider::default();
    let (stop, task) = launch(&state, provider.clone(), Duration::from_millis(25));
    timeout(Duration::from_secs(2), provider.entered.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(2), control.begin_drain().unwrap())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let store = state.storage.as_ref().unwrap();
    let paused = store.load_turn(FIRST).unwrap().unwrap();
    assert_eq!(paused.state, "Suspended");
    assert_eq!(store.load_turn(SECOND).unwrap().unwrap().state, "Admitted");
    control.resume().await.unwrap();
    sleep(DISCOVERY_INTERVAL * 2).await;
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    let resume = Request::post(format!("/api/v1/turns/{FIRST}/resume"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "request_id":"maintenance-resume",
                "idempotency_key":"maintenance-resume",
                "state_version":paused.state_version,
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        router(state.clone())
            .oneshot(resume)
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    wait_state(&state, FIRST, TurnState::Completed).await;
    wait_state(&state, SECOND, TurnState::Completed).await;
    assert_eq!(provider.calls.load(Ordering::Acquire), 3);
    stop.send(true).unwrap();
    task.await.unwrap().unwrap();
}
