//! 通过 HTTP 重新签发过期审批，保留原执行进度和总时限。

use super::*;
use axum::body::to_bytes;

async fn renew(state: &ServerState, version: i64, token: &str) -> (StatusCode, serde_json::Value) {
    let request = Request::post(format!("/api/v1/approvals/{APPROVAL_ID}/renew"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "request_id":"renewal-request",
                "idempotency_key":"renewal-key",
                "turn_state_version":version,
            })
            .to_string(),
        ))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4_096).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn expired_approval_renewal_durably_replaces_one_checkpoint_without_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approval-renewal.sqlite");
    let mut state = setup_in_store(SqliteStore::open(&path).unwrap(), &["count"], None).await;
    state.auth_token = Some("trusted-approval".into());
    let credentials =
        crate::device_credentials::create_credentials(state.storage.clone().unwrap()).unwrap();
    credentials
        .register_device("reviewer", "local-user", "fixture-review")
        .unwrap();
    let operator = credentials
        .issue_token(
            "reviewer",
            &[crate::device_credentials::TokenScope::Approve],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    state.devices = Some(credentials);
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, task) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let store = state.storage.as_ref().unwrap();
    let waiting_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    let original = store
        .load_approval_checkpoint(FIRST, waiting_version)
        .unwrap()
        .unwrap();
    let key = CheckpointSealKey::new([0x81; 32]);
    let original = codeagent_plugin_agent_runtime::v1::agent_loop::TurnCheckpoint::decode(
        &key,
        &original.sealed_json,
    )
    .unwrap();
    let original_deadline = original.approval_expiry_limit();
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute(
            "UPDATE approval_requests SET expires_at='2000-01-01T00:00:00Z' WHERE approval_id=?1",
            [APPROVAL_ID],
        )
        .unwrap();
    wait_state(&state, FIRST, TurnState::Suspended).await;
    let suspended_version = store.load_turn(FIRST).unwrap().unwrap().state_version;

    let before = store.load_turn(FIRST).unwrap().unwrap();
    for provider_active in [true, false] {
        let mut closed = state.clone();
        if provider_active {
            closed.managed_kernel = Some(crate::service::critical_kernel::closed_fixture().await);
        }
        // 隔离队列模拟一次退役，正常调度器仍可处理后续续期。
        closed.reapprovals = Default::default();
        let mut queue = closed.reapprovals.attach(&key).unwrap();
        let ready = || provider_active;
        let dispatch = StaticDispatch {
            provider: &provider,
            provider_ready: Some(&ready),
            gateway: &gate,
            observer: None,
            checkpoint_key: Some(&key),
            memory_retrieval_enabled: false,
            memory_ranker: None,
            model_runtime: None,
        };
        let (_stop, shutdown) = watch::channel(false);
        let ((unavailable, problem), ()) = tokio::join!(
            renew(&closed, suspended_version, "trusted-approval"),
            async {
                let queued = timeout(Duration::from_secs(3), queue.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let limits = SchedulerSettings::from(&Profile::default().runtime).limits;
                renewal_job(&dispatch, &closed, queued, limits, shutdown).await;
            },
        );
        assert_eq!(unavailable, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(problem["retryable"], true);
        assert_eq!(store.load_turn(FIRST).unwrap().unwrap(), before);
    }

    assert_eq!(
        renew(&state, suspended_version, "wrong-token").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        renew(&state, waiting_version, "trusted-approval").await.0,
        StatusCode::CONFLICT
    );
    gate.1.store(true, Ordering::Release);
    assert_eq!(
        renew(&state, suspended_version, "trusted-approval").await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        store.load_turn(FIRST).unwrap().unwrap().state_version,
        suspended_version,
    );
    gate.1.store(false, Ordering::Release);
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (blocked, problem) = renew(&state, suspended_version, "trusted-approval").await;
    assert_eq!(blocked, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "conflict");
    assert_eq!(problem["retryable"], true);
    assert_eq!(
        store.load_turn(FIRST).unwrap().unwrap().state_version,
        suspended_version
    );
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
    connection.execute_batch("ROLLBACK").unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_renewal BEFORE INSERT ON events
         WHEN NEW.event_type = 'ApprovalRequested' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let (rejected, problem) = renew(&state, suspended_version, "trusted-approval").await;
    assert_eq!(rejected, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(problem["retryable"], false);
    assert_eq!(
        store.load_turn(FIRST).unwrap().unwrap().state_version,
        suspended_version
    );
    connection
        .execute_batch("DROP TRIGGER reject_renewal")
        .unwrap();
    let mut retired = state.clone();
    retired.reapprovals = Default::default();
    let mut late_queue = retired.reapprovals.attach(&key).unwrap();
    let late_dispatch = StaticDispatch {
        provider: &provider,
        provider_ready: Some(&|| false),
        gateway: &gate,
        observer: None,
        checkpoint_key: Some(&key),
        memory_retrieval_enabled: false,
        memory_ranker: None,
        model_runtime: None,
    };
    let (replay, (left, right)) = tokio::join!(
        renew(&retired, suspended_version, "trusted-approval"),
        async {
            // 这条请求已完成 HTTP 阶段的检查。当前代次写回执后，退役调度仍能重放。
            let queued = timeout(Duration::from_secs(3), late_queue.recv())
                .await
                .unwrap()
                .unwrap();
            let responses = tokio::join!(
                renew(&state, suspended_version, operator.expose_secret()),
                renew(&state, suspended_version, "trusted-approval"),
            );
            let limits = SchedulerSettings::from(&Profile::default().runtime).limits;
            let (_stop, shutdown) = watch::channel(false);
            renewal_job(&late_dispatch, &retired, queued, limits, shutdown).await;
            responses
        },
    );
    assert_eq!(left, right);
    assert_eq!(left.0, StatusCode::ACCEPTED);
    assert_eq!(replay, left);
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM approval_renewal_receipts WHERE previous_approval_id=?1",
                [APPROVAL_ID],
                |row| row.get::<_, u32>(0)
            )
            .unwrap(),
        1
    );
    let new_id = left.1["approval_id"].as_str().unwrap();
    let new_version = left.1["turn_state_version"].as_i64().unwrap();
    assert_ne!(new_id, APPROVAL_ID);
    assert_eq!(new_version, suspended_version + 1);
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
    let renewed = store
        .load_approval_checkpoint(FIRST, new_version)
        .unwrap()
        .unwrap();
    let renewed = codeagent_plugin_agent_runtime::v1::agent_loop::TurnCheckpoint::decode(
        &key,
        &renewed.sealed_json,
    )
    .unwrap();
    assert_eq!(renewed.approval_expiry_limit(), original_deadline);
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        respond_to(&state, new_id, new_version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    wait_state(&state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    drop(connection);
    drop(state);
    let mut state = ServerState::try_with_storage(SqliteStore::open(&path).unwrap()).unwrap();
    state.auth_token = Some("trusted-approval".into());
    state.managed_kernel = Some(crate::service::critical_kernel::closed_fixture().await);
    assert_eq!(
        renew(&state, suspended_version, "trusted-approval").await,
        left
    );
    assert_eq!(provider.calls.load(Ordering::Acquire), 2);
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn expiry_of_original_turn_deadline_rejects_renewal_before_dispatch() {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let mut profile = Profile::default();
    profile.runtime.turn_deadline_seconds = 2;
    let settings = SchedulerSettings::from(&profile.runtime);
    let (stop, task) = launch_with_settings(&state, provider.clone(), gate.clone(), settings);
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    wait_state(&state, FIRST, TurnState::Suspended).await;
    sleep(Duration::from_millis(1100)).await;
    let store = state.storage.as_ref().unwrap();
    let suspended_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    let candidates = Request::get("/api/v1/approvals/renewal-candidates")
        .header("authorization", "Bearer trusted-approval")
        .body(Body::empty())
        .unwrap();
    let candidates = router(state.clone()).oneshot(candidates).await.unwrap();
    assert_eq!(candidates.status(), StatusCode::OK);
    let bytes = to_bytes(candidates.into_body(), 4096).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        json!({"candidates":[],"next_after":null})
    );
    assert_eq!(
        renew(&state, suspended_version, "trusted-approval").await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        store.load_turn(FIRST).unwrap().unwrap().state_version,
        suspended_version
    );
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
    stop.send(true).unwrap();
    task.await.unwrap();
}
