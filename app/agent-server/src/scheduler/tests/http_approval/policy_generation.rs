//! 已退役的 Policy 代不能接受首次批准，历史回执和终止决策仍可处理。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::service::critical_policy::{PolicyPlugin, PolicyService};
use agent_contracts::PluginId;
use cordis_kernel::Service;

#[tokio::test]
async fn first_linked_approval_requires_the_current_policy_generation() {
    let (mut state, version) = pending_approval().await;
    let mut runtime = BuiltinRuntime::new();
    mount_policy(&mut runtime, &mut state).await;
    let retired = state.clone();
    assert!(
        runtime
            .unmount(&PluginId::from(PolicyService::NAME))
            .await
            .unwrap()
    );
    mount_policy(&mut runtime, &mut state).await;

    let rejected = respond_result(
        &retired,
        APPROVAL_ID,
        version,
        "trusted-approval",
        "approved",
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(rejected.into_body(), 4096)
        .await
        .unwrap();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["retryable"], true);
    let store = state.storage.as_ref().unwrap();
    assert!(
        store
            .read_events("scheduled", 0, 100)
            .unwrap()
            .iter()
            .all(|event| event.event_type != "ApprovalResolved")
    );

    assert_eq!(
        respond(&state, version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        respond(&retired, version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        store
            .read_events("scheduled", 0, 100)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "ApprovalResolved")
            .count(),
        1
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn retired_policy_does_not_block_terminal_linked_decisions() {
    for decision in ["denied", "cancelled"] {
        let (mut state, version) = pending_approval().await;
        let mut runtime = BuiltinRuntime::new();
        mount_policy(&mut runtime, &mut state).await;
        runtime.shutdown().await.unwrap();

        assert_eq!(
            respond(&state, version, "trusted-approval", decision).await,
            StatusCode::ACCEPTED
        );
    }
}

async fn pending_approval() -> (ServerState, i64) {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let (stop, running) = launch(&state, ApprovalProvider::default(), ApprovalGate::default());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    let version = state
        .storage
        .as_ref()
        .unwrap()
        .load_turn(FIRST)
        .unwrap()
        .unwrap()
        .state_version;
    (state, version)
}

async fn mount_policy(runtime: &mut BuiltinRuntime, state: &mut ServerState) {
    runtime
        .mount(
            PluginId::from(PolicyService::NAME),
            PolicyPlugin::default(),
            state.capability_gateway.clone(),
        )
        .await
        .unwrap();
    state
        .bind_policy(runtime.service::<PolicyService>().unwrap())
        .unwrap();
}
