//! 真实事务上的 Turn 恢复、队列释放及执行回执。

use super::*;

#[tokio::test]
async fn durable_cancellation_releases_capacity_and_activates_the_next_queued_turn() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "cancel-queue";
    persist_session(&store, session).unwrap();
    let state = ServerState::with_storage(store.clone());
    state.app.lock().unwrap().create_session(session.into());
    let app = router(state);
    for id in 1..=8 {
        let response = app
            .clone()
            .oneshot(submit_request(session, id))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
    let cancel_request = || {
        Request::builder()
        .method("POST")
        .uri(format!("/api/v1/turns/{session}-turn-1/cancel"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"request_id":"cancel-1","idempotency_key":"cancel-1","reason":"test","state_version":2}"#))
        .unwrap()
    };
    let response = app.clone().oneshot(cancel_request()).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let replay = app.clone().oneshot(cancel_request()).await.unwrap();
    assert_eq!(replay.status(), StatusCode::ACCEPTED);
    let response = app
        .clone()
        .oneshot(submit_request(session, 9))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let second = router(ServerState::with_storage(store.clone()))
        .oneshot(submit_request(session, 2))
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::ACCEPTED);
    let second_body = to_bytes(second.into_body(), 4096).await.unwrap();
    let second_view: serde_json::Value = serde_json::from_slice(&second_body).unwrap();
    assert_eq!(second_view["state"], "Admitted");
    assert_eq!(second_view["state_version"], 1);
    let events = store.read_events(session, 0, 32).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "TurnCancelled")
            .count(),
        1
    );
}

#[tokio::test]
async fn restarted_service_restores_queue_and_does_not_automatically_restart_interrupted_turn() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "recover-queue";
    persist_session(&store, session).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    let app = router(state);
    for number in 1..=2 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, number))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    drop(app);
    let resumed = ServerState::try_with_storage(store.clone()).unwrap();
    {
        let app = resumed.app.lock().unwrap();
        let coordinator = app.session(&session.into()).unwrap();
        assert_eq!(coordinator.queued_len(), 1);
        assert_eq!(
            coordinator.active_turn().unwrap().state,
            core_contracts::TurnState::Suspended
        );
    }
    let app = router(resumed);
    let replay = app
        .clone()
        .oneshot(submit_request(session, 1))
        .await
        .unwrap();
    let body = to_bytes(replay.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["turn_id"], "recover-queue-turn-1");
    assert_eq!(view["state"], "Running");
    assert_eq!(view["state_version"], 2);
    let resume = Request::builder()
        .method("POST")
        .uri("/api/v1/turns/recover-queue-turn-1/resume")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"resume-1","idempotency_key":"resume-1","state_version":3}"#,
        ))
        .unwrap();
    let response = app.oneshot(resume).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let durable = store.load_turn("recover-queue-turn-1").unwrap().unwrap();
    assert_eq!(durable.state, "Running");
    assert_eq!(durable.state_version, 5);
}

#[tokio::test]
async fn legacy_queue_rows_restore_in_fifo_order_and_keep_original_turn_ids() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "legacy-queue";
    persist_session(&store, session).unwrap();
    for number in 1..=2 {
        let turn = format!("{session}-turn-{number}");
        let message = format!("{turn}-input");
        store
            .create_message_turn_and_admit_queue(
                &turn,
                session,
                &format!("branch-{session}"),
                &message,
                "config-default",
                "{}",
                "{}",
                "{}",
                &format!("queue-{turn}"),
                &format!("r-{number}"),
                &format!("i-{number}"),
                &message,
                "user",
                Some("hello"),
                "runtime-input",
                "2026-11-22T00:00:00Z",
            )
            .unwrap();
    }
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    {
        let app = state.app.lock().unwrap();
        let coordinator = app.session(&session.into()).unwrap();
        assert_eq!(
            coordinator.active_turn().unwrap().turn_id.as_str(),
            "legacy-queue-turn-1"
        );
        assert_eq!(coordinator.queued_len(), 1);
    }
    let completed = state.finish_turn(&"legacy-queue-turn-1".into(), 2).unwrap();
    assert_eq!(completed.state, core_contracts::TurnState::Completed);
    assert!(state.finish_turn(&"legacy-queue-turn-1".into(), 2).is_err());
    let app = router(state);
    assert_eq!(
        app.clone()
            .oneshot(submit_request(session, 2))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let result = app.oneshot(submit_request(session, 3)).await.unwrap();
    assert_eq!(result.status(), StatusCode::ACCEPTED);
    let body = to_bytes(result.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["turn_id"], "legacy-queue-turn-3");
    assert_eq!(view["state"], "Admitted");
    let events = store.read_events(session, 0, 32).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "TurnCompleted")
            .count(),
        1
    );
}

#[test]
fn old_opaque_queue_refs_are_recovered_only_with_a_unique_admission_fact() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "opaque-queue";
    persist_session(&store, session).unwrap();
    store
        .create_message_turn_and_admit_queue(
            "old-turn",
            session,
            "branch-opaque-queue",
            "old-message",
            "config-default",
            "{}",
            "{}",
            "{}",
            "opaque-queue-id",
            "old-request",
            "old-key",
            "opaque-ref",
            "user",
            Some("hello"),
            "digest",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    assert_eq!(
        state
            .app
            .lock()
            .unwrap()
            .session(&session.into())
            .unwrap()
            .active_turn()
            .unwrap()
            .turn_id
            .as_str(),
        "old-turn"
    );
    state.finish_turn(&"old-turn".into(), 2).unwrap();
    store
        .admit_queue_entry(
            session,
            "dangling",
            "dangling",
            "dangling",
            "unknown",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    assert!(matches!(
        ServerState::try_with_storage(store),
        Err(codeagent_plugin_session_management::storage::StorageError::Recovery(_))
    ));
}

#[tokio::test]
async fn cancelling_a_terminal_turn_binds_the_noop_receipt_to_the_original_command() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "terminal-noop";
    persist_session(&store, session).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    let app = router(state.clone());
    assert_eq!(
        app.clone()
            .oneshot(submit_request(session, 1))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let completed = state
        .finish_turn(&"terminal-noop-turn-1".into(), 2)
        .unwrap();
    let cancel = |reason| {
        Request::builder().method("POST").uri("/api/v1/turns/terminal-noop-turn-1/cancel")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({
            "request_id": "cancel-terminal", "idempotency_key": "cancel-terminal", "reason": reason,
            "state_version": completed.state_version,
        }).to_string())).unwrap()
    };
    assert_eq!(
        app.clone().oneshot(cancel("first")).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        app.clone().oneshot(cancel("first")).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        app.oneshot(cancel("different")).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert!(
        !store
            .read_events(session, 0, 8)
            .unwrap()
            .iter()
            .any(|event| event.event_type == "TurnCancelled")
    );
}

#[tokio::test]
async fn runtime_state_changes_and_assistant_output_commit_with_the_turn_version() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "runtime-states";
    persist_session(&store, session).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    let app = router(state.clone());
    for number in 1..=2 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, number))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    let turn = "runtime-states-turn-1".into();
    assert_eq!(
        store.load_turn_input("runtime-states-turn-1").unwrap(),
        Some((session.into(), "hello".into()))
    );
    let approval = state
        .persist_turn_state(&turn, 2, core_contracts::TurnState::WaitingApproval)
        .unwrap();
    assert_eq!(approval.state_version, 3);
    let resumed = state
        .persist_turn_state(&turn, 3, core_contracts::TurnState::Running)
        .unwrap();
    assert_eq!(resumed.state_version, 4);
    let completed = state.finish_turn_with_output(&turn, 4, "answer").unwrap();
    assert_eq!(completed.state_version, 6);
    let events = store.read_events(session, 0, 16).unwrap();
    let output = events
        .iter()
        .find(|event| event.event_type == "TurnCompleted")
        .unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(output.payload_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        payload["output_message_id"],
        "runtime-states-turn-1:assistant:6"
    );
    let next = state
        .persist_turn_state(
            &"runtime-states-turn-2".into(),
            2,
            core_contracts::TurnState::Failed,
        )
        .unwrap();
    assert_eq!(next.state_version, 3);
    assert!(
        state
            .app
            .lock()
            .unwrap()
            .session(&session.into())
            .unwrap()
            .active_turn()
            .is_none()
    );
}

#[tokio::test]
async fn failed_cancel_transaction_leaves_active_turn_and_queue_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.sqlite");
    let store = SqliteStore::open(&db).unwrap();
    let session = "rollback-queue";
    persist_session(&store, session).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    let app = router(state.clone());
    for number in 1..=2 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, number))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    let trigger = rusqlite::Connection::open(&db).unwrap();
    trigger.execute_batch("CREATE TRIGGER reject_promotion BEFORE INSERT ON events WHEN NEW.event_type = 'TurnStarted' BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
    let cancel = || {
        Request::builder().method("POST").uri("/api/v1/turns/rollback-queue-turn-1/cancel")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"request_id":"cancel-1","idempotency_key":"cancel-1","reason":"test","state_version":2}"#)).unwrap()
    };
    assert_eq!(
        app.clone().oneshot(cancel()).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    {
        let app = state.app.lock().unwrap();
        let coordinator = app.session(&session.into()).unwrap();
        assert_eq!(
            coordinator.active_turn().unwrap().state,
            core_contracts::TurnState::Running
        );
        assert!(!coordinator.active_turn().unwrap().is_cancelled());
        assert_eq!(coordinator.queued_len(), 1);
    }
    assert_eq!(
        store
            .load_turn("rollback-queue-turn-1")
            .unwrap()
            .unwrap()
            .state,
        "Running"
    );
    assert_eq!(
        store
            .load_turn("rollback-queue-turn-2")
            .unwrap()
            .unwrap()
            .state,
        "Admitted"
    );
    trigger
        .execute_batch("DROP TRIGGER reject_promotion")
        .unwrap();
    assert_eq!(
        app.oneshot(cancel()).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn cancellation_does_not_release_a_turn_with_an_unresolved_invocation() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.sqlite");
    let store = SqliteStore::open(&db).unwrap();
    let session = "reconcile-queue";
    persist_session(&store, session).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    let app = router(state.clone());
    for number in 1..=2 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, number))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    let connection = rusqlite::Connection::open(db).unwrap();
    connection.execute(
        "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version, request_digest,
            phase, side_effect_state) VALUES ('unresolved', 'reconcile-queue-turn-1', 'Tool',
            'plugin', '1.0.0', 'digest', 'Started', 'IntentRecorded')", [],
    ).unwrap();
    let cancel = Request::builder().method("POST").uri("/api/v1/turns/reconcile-queue-turn-1/cancel")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"request_id":"cancel-1","idempotency_key":"cancel-1","reason":"test","state_version":2}"#)).unwrap();
    assert_eq!(
        app.oneshot(cancel).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let app_state = state.app.lock().unwrap();
    let coordinator = app_state.session(&session.into()).unwrap();
    assert!(!coordinator.active_turn().unwrap().is_cancelled());
    assert_eq!(coordinator.queued_len(), 1);
    assert_eq!(
        store
            .load_turn("reconcile-queue-turn-1")
            .unwrap()
            .unwrap()
            .state,
        "Running"
    );
    assert_eq!(
        store
            .load_turn("reconcile-queue-turn-2")
            .unwrap()
            .unwrap()
            .state,
        "Admitted"
    );
    drop(app_state);
    let restarted = ServerState::try_with_storage(store.clone()).unwrap();
    let restored = restarted.app.lock().unwrap();
    let coordinator = restored.session(&session.into()).unwrap();
    assert_eq!(
        coordinator.active_turn().unwrap().state,
        core_contracts::TurnState::Reconcile
    );
    assert_eq!(coordinator.queued_len(), 1);
    let events = store.read_events(session, 0, 32).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "InvocationOutcomeUnknown")
            .count(),
        1
    );
}

#[tokio::test]
async fn lower_queue_limit_preserves_existing_entries_and_blocks_only_new_admissions() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session = "bounded-queue";
    persist_session(&store, session).unwrap();
    let app = router(ServerState::try_with_storage(store.clone()).unwrap());
    for number in 1..=3 {
        assert_eq!(
            app.clone()
                .oneshot(submit_request(session, number))
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
    }
    assert!(store.clone().with_queue_limit(0).is_err());
    assert!(store.clone().with_queue_limit(9).is_err());
    let bounded = store.with_queue_limit(2).unwrap();
    let state = ServerState::try_with_storage(bounded.clone()).unwrap();
    assert_eq!(
        state
            .app
            .lock()
            .unwrap()
            .session(&session.into())
            .unwrap()
            .queued_len(),
        2
    );
    let app = router(state.clone());
    assert_eq!(
        app.clone()
            .oneshot(submit_request(session, 4))
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let cancel = |number| {
        Request::builder().method("POST").uri(format!("/api/v1/turns/{session}-turn-{number}/cancel"))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({
            "request_id": format!("cancel-{number}"), "idempotency_key": format!("cancel-{number}"),
            "reason": "test", "state_version": 1,
        }).to_string())).unwrap()
    };
    assert_eq!(
        app.clone().oneshot(cancel(3)).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        app.clone()
            .oneshot(submit_request(session, 4))
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        app.clone().oneshot(cancel(2)).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        app.oneshot(submit_request(session, 4))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    assert!(matches!(
        bounded.admit_queue_entry(session, "extra", "extra", "extra", "ignored", "now"),
        Err(codeagent_plugin_session_management::storage::StorageError::QueueFull)
    ));
}
