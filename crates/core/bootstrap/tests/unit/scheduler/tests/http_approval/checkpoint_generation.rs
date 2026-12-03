//! 审批已提交后，旧存储代次仍不能消费检查点或派发工具。

use super::*;
use crate::approval::store::{RuntimeApprovalPlugin, RuntimeApprovalService};
use authorization_and_approval_contracts::RuntimeApprovalStoreError;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};

#[tokio::test]
async fn retired_store_leaves_an_approved_checkpoint_unconsumed() {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let store = state.storage.as_ref().unwrap().clone();
    let prepared = PreparedPlugin::prepare(RuntimeApprovalPlugin, Arc::new(store.clone())).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();
    state.bind_runtime_approval(
        context
            .reflect()
            .get::<RuntimeApprovalService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );

    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    let waiting = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
    assert_eq!(
        respond(
            &state,
            waiting.state_version,
            "trusted-approval",
            "approved"
        )
        .await,
        StatusCode::ACCEPTED
    );
    let before = store
        .load_approval_checkpoint(FIRST, waiting.state_version)
        .unwrap()
        .unwrap();
    let key = CheckpointSealKey::new([0x81; 32]);
    let retired = StaticDispatch {
        provider: &provider,
        provider_ready: Some(&|| false),
        gateway: &gate,
        observer: None,
        checkpoint_key: Some(&key),
        memory_retrieval_enabled: false,
        memory_ranker: None,
    };
    let (_stop, shutdown) = watch::channel(false);
    let retired_provider = execute_turn(
        &retired,
        &state,
        waiting.clone(),
        SchedulerSettings::from(&Profile::default().runtime),
        shutdown.clone(),
        CancellationToken::new(),
        Some(LinkedApprovalState::Approved),
    )
    .await;
    assert!(matches!(
        retired_provider.result,
        Err(TurnRunnerError::KernelUnavailable)
    ));
    assert!(
        store
            .load_approval_checkpoint(FIRST, before.waiting_version)
            .unwrap()
            .as_ref()
            == Some(&before)
    );
    fiber.dispose().await.unwrap();
    let dispatch = StaticDispatch {
        provider_ready: None,
        ..retired
    };
    let completion = execute_turn(
        &dispatch,
        &state,
        waiting,
        SchedulerSettings::from(&Profile::default().runtime),
        shutdown,
        CancellationToken::new(),
        Some(LinkedApprovalState::Approved),
    )
    .await;
    assert!(matches!(
        completion.result,
        Err(TurnRunnerError::CheckpointStorage(
            RuntimeApprovalStoreError::Unavailable
        ))
    ));
    assert!(
        store
            .load_approval_checkpoint(FIRST, before.waiting_version)
            .unwrap()
            .as_ref()
            == Some(&before)
    );
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
}
