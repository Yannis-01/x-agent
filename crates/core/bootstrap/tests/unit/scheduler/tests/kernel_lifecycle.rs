//! 已退场的内核不能接管普通调度或在线装配的作业。

use super::*;
use crate::service::critical_kernel::closed_fixture;
use codeagent_plugin_model_providers::{
    LoopbackModelPlugin, LoopbackModelProvider, LoopbackModelService,
};
use cordis_rs::sdk::PropertyContextExt as _;

#[tokio::test]
async fn closed_kernel_prevents_static_and_online_dispatch_from_claiming_work() {
    let mut state = setup(&["persisted input"]).await;
    state.managed_kernel = Some(closed_fixture().await);
    let provider = Provider::default();
    let regular = StaticDispatch {
        provider: &provider,
        provider_ready: None,
        gateway: &TextGate,
        observer: None,
        checkpoint_key: None,
        memory_retrieval_enabled: false,
        memory_ranker: None,
    };
    assert_not_claimed(&state, &regular).await;
    assert_eq!(provider.calls.load(Ordering::Acquire), 0);

    let (online, fiber) = online_fixture().await;
    assert_not_claimed(&state, &online).await;
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn retired_loopback_provider_leaves_online_turn_unclaimed() {
    let state = setup(&["persisted input"]).await;
    let (online, fiber) = online_fixture().await;
    assert!(online.admission_identity().is_some());
    fiber.dispose().await.unwrap();
    assert!(online.admission_identity().is_none());
    assert_not_claimed(&state, &online).await;
}

#[tokio::test]
async fn retired_static_model_neither_claims_work_nor_pins_an_unbound_turn() {
    let state = setup(&["persisted input"]).await;
    let (online, fiber) = online_fixture().await;
    let provider = &online.base_provider;
    let ready = || provider.is_active();
    let dispatch = StaticDispatch {
        provider,
        provider_ready: Some(&ready),
        gateway: &TextGate,
        observer: None,
        checkpoint_key: None,
        memory_retrieval_enabled: false,
        memory_ranker: None,
    };
    fiber.dispose().await.unwrap();
    assert_not_claimed(&state, &dispatch).await;
    let store = state.storage.as_ref().unwrap();
    let turn = store.load_turn(FIRST).unwrap().unwrap();
    assert!(
        store
            .load_turn_provider_config(FIRST, "scheduled", turn.state_version)
            .unwrap()
            .is_none()
    );
}

async fn online_fixture() -> (OnlineDispatch<TextGate>, cordis_rs::FiberHandle) {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let provider =
        LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "fixture", None).unwrap();
    let fiber = context
        .spawn(cordis_rs::PreparedPlugin::prepare(LoopbackModelPlugin, provider).unwrap())
        .await
        .unwrap();
    let service = context
        .reflect()
        .get::<LoopbackModelService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let dispatch = OnlineDispatch {
        base_provider: service.as_ref().clone(),
        base_gateway: TextGate,
        base_fingerprint: None,
        worker: None,
        wasi: None,
        gated_operations: Vec::new(),
        checkpoint_key: None,
        memory_ranker: None,
        settings: SchedulerSettings::from(&Profile::default().runtime),
    };
    (dispatch, fiber)
}

async fn assert_not_claimed(state: &ServerState, dispatch: &impl DispatchRuntime) {
    let store = state.storage.as_ref().unwrap();
    let before = store.load_turn(FIRST).unwrap().unwrap();
    let turn = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
    let (_stop, shutdown) = watch::channel(false);
    let completed = timeout(
        Duration::from_secs(2),
        execute_turn(
            dispatch,
            state,
            turn,
            SchedulerSettings::from(&Profile::default().runtime),
            shutdown,
            CancellationToken::new(),
            None,
        ),
    )
    .await
    .expect("已关闭内核的派发应立即失败");
    assert!(matches!(
        completed.result,
        Err(TurnRunnerError::KernelUnavailable)
    ));
    assert_eq!(store.load_turn(FIRST).unwrap().unwrap(), before);
}

#[test]
fn an_unavailable_kernel_backs_off_and_retries_the_same_turn_version() {
    for (state, approval) in [
        (TurnState::Running, None),
        (
            TurnState::WaitingApproval,
            Some(LinkedApprovalState::Approved),
        ),
    ] {
        let mut work = WorkSet::default();
        let turn = TurnSnapshot {
            turn_id: FIRST.into(),
            session_id: "scheduled".into(),
            state,
            state_version: 1,
        };
        assert!(work.reserve(&turn, approval).is_some());
        assert!(
            work.complete(Completion {
                turn: turn.clone(),
                result: Err(TurnRunnerError::KernelUnavailable),
                approval,
            })
            .is_none()
        );
        assert!(work.reserve(&turn, approval).is_none());
        let retry = work
            .blocked
            .get_mut(&(turn.turn_id.clone(), turn.state_version, approval))
            .unwrap();
        assert!(retry.is_some());
        *retry = Some(Instant::now());
        assert!(work.reserve(&turn, approval).is_some());
    }
}
