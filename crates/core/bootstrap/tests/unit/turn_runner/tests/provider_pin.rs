//! 显式恢复后的首次模型调用仍使用原 WASI 配置。

use super::*;
use axum::{Json, Router, routing::post};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_session_management::storage::{MessageTurnAdmission, TurnVersion};
use serde_json::json;
use std::sync::atomic::AtomicUsize;

#[tokio::test]
async fn queued_turn_keeps_the_admitted_provider_before_any_dispatch_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("database.sqlite");
    let configured = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "old", None)
        .unwrap()
        .with_tool_fingerprint([0x23; 32]);
    let identity = configured.approval_provider_identity().unwrap();
    {
        let mut state = setup_with_store(SqliteStore::open(&path).unwrap(), &["block queue"]).await;
        let expected = identity.clone();
        state.admission_provider = Some(Arc::new(move || Some(expected.clone())));
        let submit = Request::post(format!("/api/v1/sessions/{SESSION}/turns"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "request_id": "queued-before-restart",
                    "idempotency_key": "queued-before-restart",
                    "input": "wait for the execution slot"
                })
                .to_string(),
            ))
            .unwrap();
        assert_eq!(
            router(state.clone())
                .oneshot(submit)
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
        assert_eq!(
            state
                .storage
                .as_ref()
                .unwrap()
                .load_turn(SECOND)
                .unwrap()
                .unwrap()
                .state,
            "Admitted"
        );
    }
    let store = SqliteStore::open(&path).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    // 重启后先恢复被中断的首轮，再取消它以释放会话执行槽。
    resume(&state, &store, 0).await;
    let first = store.load_turn(FIRST).unwrap().unwrap();
    let cancel = Request::post(format!("/api/v1/turns/{FIRST}/cancel"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "request_id": "cancel-blocker",
                "idempotency_key": "cancel-blocker",
                "reason": "exercise the restored queue",
                "state_version": first.state_version
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        router(state).oneshot(cancel).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let queued = store.load_turn(SECOND).unwrap().unwrap();
    assert_eq!(queued.state, "Running");
    let saved = store
        .load_turn_provider_config(SECOND, SESSION, queued.state_version)
        .unwrap()
        .unwrap();
    assert_eq!(saved.plugin_id, identity.plugin_id);
    assert_eq!(saved.plugin_version, identity.plugin_version);
    assert_eq!(saved.config_digest, hex::encode(identity.config_digest));
}

#[tokio::test]
async fn reloaded_turn_with_a_model_credential_pin_rejects_a_replacement_provider() {
    let store = SqliteStore::open_in_memory().unwrap();
    let _original = setup_with_store(store.clone(), &[]).await;
    let scope = "f".repeat(64);
    store
        .admit_scoped_local_turn(
            MessageTurnAdmission {
                turn_id: FIRST,
                session_id: SESSION,
                branch_id: "branch-run-session",
                input_message_id: "protected-input",
                config_snapshot_id: "config-default",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: "protected-queue",
                request_id: "protected",
                idempotency_key: "protected",
                input_reference: "protected-input",
                role: "user",
                content_json: Some("private original model input"),
                content_digest: "fixture",
                now: "2026-11-23T00:00:00Z",
            },
            TurnVersion {
                state: "Admitted",
                version: 1,
            },
            "[]",
            None,
            Some(&scope),
        )
        .unwrap();
    let state = ServerState::try_with_storage(store).unwrap();
    let replacement = Provider::new([Ok(ModelAction::Final("wrong route".into()))]);
    let gate = TextGate::default();
    let outcome = TurnRunner::new(&replacement, &gate)
        .run_active(&state, &TurnId::from(FIRST), context())
        .await;
    assert!(matches!(outcome,
        Err(TurnRunnerError::Kernel(error)) if error.category == ErrorCategory::Conflict));
    assert!(replacement.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reloaded_turn_refuses_a_replaced_or_removed_wasi_package_before_model_dispatch() {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&count);
    let router = Router::new().route("/v1/chat/completions", post(move || {
        let calls = Arc::clone(&calls);
        async move {
            let status = if calls.fetch_add(1, Ordering::AcqRel) == 0 {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::OK
            };
            (status, Json(json!({
                "choices": [{"finish_reason":"stop","message":{"role":"assistant","content":"model result"}}],
                "usage": {"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}
            })))
        }
    }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let upstream = tokio::spawn(axum::serve(socket, router).into_future());
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("database.sqlite");
    let gate = TextGate::default();
    let configured = |digest: u8| {
        LoopbackModelProvider::new(addr, "model", None)
            .unwrap()
            .with_text_tools(vec![TextOperation::Uppercase])
            .with_tool_fingerprint([digest; 32])
    };
    let turn_id = TurnId::from(FIRST);

    {
        let state = setup_with_store(SqliteStore::open(&path).unwrap(), &["before restart"]).await;
        let provider = configured(1);
        let result = TurnRunner::new(&provider, &gate)
            .run_active(&state, &turn_id, context())
            .await;
        assert!(
            matches!(result, Err(TurnRunnerError::Kernel(error)) if error.category == ErrorCategory::Unavailable)
        );
    }
    let store = SqliteStore::open(&path).unwrap();
    let state = ServerState::try_with_storage(store.clone()).unwrap();
    let removed = LoopbackModelProvider::new(addr, "model", None).unwrap();
    for (index, provider) in [configured(2), removed].iter().enumerate() {
        resume(&state, &store, index).await;
        let result = TurnRunner::new(provider, &gate)
            .run_active(&state, &turn_id, context())
            .await;
        assert!(
            matches!(result, Err(TurnRunnerError::Kernel(error)) if error.category == ErrorCategory::Conflict)
        );
        assert_eq!(count.load(Ordering::Acquire), 1);
    }
    resume(&state, &store, 2).await;
    let provider = configured(1);
    let result = TurnRunner::new(&provider, &gate)
        .run_active(&state, &turn_id, context())
        .await;
    assert!(matches!(result, Ok(TurnRunOutcome::Completed { .. })));
    assert_eq!(count.load(Ordering::Acquire), 2);
    upstream.abort();
}

async fn resume(state: &ServerState, store: &SqliteStore, index: usize) {
    let current = store.load_turn(FIRST).unwrap().unwrap();
    let resume = Request::post(format!("/api/v1/turns/{FIRST}/resume"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "request_id": format!("resume-{index}"),
                "idempotency_key": format!("key-{index}"),
                "state_version": current.state_version,
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        super::router(state.clone())
            .oneshot(resume)
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
}
