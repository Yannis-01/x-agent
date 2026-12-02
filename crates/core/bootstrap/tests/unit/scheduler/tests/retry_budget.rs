//! 验证重启后显式重试保留已提交的模型预算。

use super::*;
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    Budget, ModelFailure, TextProviderIdentity,
};
use codeagent_plugin_session_management::storage::ProviderCallStart;

const IDENTITY: TextProviderIdentity = TextProviderIdentity {
    plugin_id: std::borrow::Cow::Borrowed("test.model"),
    plugin_version: std::borrow::Cow::Borrowed("1"),
    config_digest: [0xbb; 32],
};

struct RetryModel {
    provider: Provider,
    trusted: bool,
}

#[tokio::test]
async fn provider_observation_commits_usage_and_original_time_budget() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("budget.sqlite");
    let state = setup_in_store(SqliteStore::open(&path).unwrap(), &["billable text"], None).await;
    let scheduler = TurnScheduler::new(BilledModel { reject: false }, TextGate);
    let (stop, signal) = watch::channel(false);
    let running = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                running,
                SchedulerSettings::from(&Profile::default().runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    let snapshot: String = rusqlite::Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT budget_snapshot_json FROM turns WHERE turn_id = ?1",
            [FIRST],
            |row| row.get(0),
        )
        .unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(snapshot["usage"]["input_tokens"], 7);
    assert_eq!(snapshot["usage"]["output_tokens"], 3);
    assert_eq!(snapshot["awaiting_usage"], false);
    assert!(snapshot["timing"]["expires_at"]["secs"].is_number());
}

#[tokio::test]
async fn provider_rejection_commits_failed_fact_and_settles_confirmed_usage() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("billed-rejection.sqlite");
    let state = setup_in_store(
        SqliteStore::open(&path).unwrap(),
        &["billable rejection"],
        None,
    )
    .await;
    let scheduler = TurnScheduler::new(BilledModel { reject: true }, TextGate);
    let (stop, signal) = watch::channel(false);
    let running = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                running,
                SchedulerSettings::from(&Profile::default().runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, FIRST, TurnState::Failed).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    let db = rusqlite::Connection::open(path).unwrap();
    let (phase, category, snapshot): (String, String, String) = db
        .query_row(
            "SELECT i.phase, i.error_category, t.budget_snapshot_json
         FROM invocations i JOIN turns t USING(turn_id)
         WHERE t.turn_id = ?1 AND i.kind = 'TextProvider'",
            [FIRST],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(phase, "Failed");
    assert_eq!(category, ErrorCategory::ResourceExhausted.code());
    assert_eq!(snapshot["usage"]["input_tokens"], 7);
    assert_eq!(snapshot["usage"]["output_tokens"], 3);
    assert_eq!(snapshot["awaiting_usage"], false);

    let fact: String = db.query_row(
        "SELECT payload_json FROM events WHERE turn_id = ?1 AND event_type = 'ProviderCallFinished'",
        [FIRST],
        |row| row.get(0),
    ).unwrap();
    let fact: serde_json::Value = serde_json::from_str(&fact).unwrap();
    assert_eq!(fact["phase"], "Failed");
    assert_eq!(
        fact["error_category"],
        ErrorCategory::ResourceExhausted.code()
    );
}

struct BilledModel {
    reject: bool,
}

impl KernelModelProvider for BilledModel {
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(IDENTITY)
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        self.complete_measured(request, context)
            .await
            .map_err(|failure| failure.category)
    }

    async fn complete_measured(
        &self,
        _request: KernelModelRequest<'_>,
        _context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        let usage = ModelUsage {
            input_tokens: 7,
            output_tokens: 3,
            ..ModelUsage::default()
        };
        if self.reject {
            return Err(ModelFailure {
                category: ErrorCategory::ResourceExhausted,
                usage: Some(usage),
            });
        }
        Ok(ModelReply {
            action: ModelAction::Final("charged".into()),
            usage,
        })
    }
}

impl KernelModelProvider for RetryModel {
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.trusted.then_some(IDENTITY)
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        call: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        self.provider.complete(request, call).await
    }
}

#[tokio::test]
async fn restarted_text_retry_uses_remaining_steps_and_cannot_dispatch_tools() {
    for (max_steps, trusted, ask_tool, calls, expected) in [
        (None, false, true, 1, TurnState::WaitingApproval),
        (Some(1), true, false, 0, TurnState::Failed),
        (Some(2), true, false, 1, TurnState::Completed),
        (Some(3), true, true, 1, TurnState::Failed),
        (Some(3), false, false, 0, TurnState::Failed),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("retry.sqlite");
        let initial =
            setup_in_store(SqliteStore::open(&path).unwrap(), &["retry input"], None).await;
        if let Some(max_steps) = max_steps {
            let store = initial.storage.as_ref().unwrap();
            let execution = store
                .load_turn_conversation(FIRST, 1024)
                .unwrap()
                .unwrap()
                .execution;
            store
                .record_text_provider_start(ProviderCallStart {
                    invocation_id: "interrupted-model",
                    session_id: "scheduled",
                    turn_id: FIRST,
                    turn_version: execution.state_version,
                    owner_id: &execution.owner_id,
                    workspace_id: &execution.workspace_id,
                    plugin_id: "test.model",
                    plugin_version: "1",
                    config_digest: &"bb".repeat(32),
                    request_digest: &"aa".repeat(32),
                    budget_snapshot: &serde_json::to_string(&Budget {
                        used_steps: 1,
                        ..Budget::new(max_steps, 32)
                    })
                    .unwrap(),
                })
                .unwrap();
        }
        drop(initial);

        let restarted = ServerState::try_with_storage(SqliteStore::open(&path).unwrap()).unwrap();
        let suspended = restarted.app.lock().unwrap().turn(&FIRST.into()).unwrap();
        assert_eq!(suspended.state, TurnState::Suspended);
        let resume = Request::post(format!("/api/v1/turns/{FIRST}/resume"))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "request_id": "retry-command", "idempotency_key": "retry-receipt",
                    "state_version": suspended.state_version,
                })
                .to_string(),
            ))
            .unwrap();
        assert_eq!(
            router(restarted.clone())
                .oneshot(resume)
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );

        let provider = Provider {
            ask_tool,
            ..Provider::default()
        };
        let scheduler = TurnScheduler::new(
            RetryModel {
                provider: provider.clone(),
                trusted,
            },
            TextGate,
        );
        let (stop, signal) = watch::channel(false);
        let running = restarted.clone();
        let task = tokio::spawn(async move {
            scheduler
                .run(
                    running,
                    SchedulerSettings::from(&Profile::default().runtime),
                    signal,
                )
                .await
                .unwrap();
        });
        wait_state(&restarted, FIRST, expected).await;
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(provider.calls.load(Ordering::Acquire), calls);

        let db = rusqlite::Connection::open(&path).unwrap();
        let snapshot: String = db
            .query_row(
                "SELECT budget_snapshot_json FROM turns WHERE turn_id = ?1",
                [FIRST],
                |row| row.get(0),
            )
            .unwrap();
        if let Some(max_steps) = max_steps {
            let budget: Budget = serde_json::from_str(&snapshot).unwrap_or_else(|_| {
                serde_json::from_str::<
                    codeagent_plugin_agent_runtime_v2::v1::agent_loop::TextBudgetSnapshot,
                >(&snapshot)
                .unwrap()
                .budget
            });
            assert_eq!(
                budget,
                Budget {
                    used_steps: 1 + calls as u32,
                    ..Budget::new(max_steps, 32)
                }
            );
        } else {
            assert_eq!(snapshot, "{}");
        }
    }
}

#[tokio::test]
async fn restarted_text_retry_sends_only_confirmed_remaining_tokens() {
    for (awaiting_usage, expected) in [(false, Some(5)), (true, None)] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recorded.sqlite");
        let active = setup_in_store(SqliteStore::open(&path).unwrap(), &["retry"], None).await;
        let store = active.storage.as_ref().unwrap();
        let execution = store
            .load_turn_conversation(FIRST, 1024)
            .unwrap()
            .unwrap()
            .execution;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let mut snapshot = serde_json::json!({
            "budget": {"max_steps": 3, "max_tool_calls": 32, "used_steps": 1, "used_tool_calls": 0},
            "usage": {"input_tokens": 0, "output_tokens": 0, "cached_input_tokens": 0, "cost_micros": 0},
            "timing": {"issued_at": now, "expires_at": now + Duration::from_secs(30)},
            "max_tokens": 20, "max_cost_micros": 0, "awaiting_usage": true,
        });
        store
            .record_text_provider_start(ProviderCallStart {
                invocation_id: "model-before-restart",
                session_id: "scheduled",
                turn_id: FIRST,
                turn_version: execution.state_version,
                owner_id: &execution.owner_id,
                workspace_id: &execution.workspace_id,
                plugin_id: "test.model",
                plugin_version: "1",
                config_digest: &"bb".repeat(32),
                request_digest: &"aa".repeat(32),
                budget_snapshot: &snapshot.to_string(),
            })
            .unwrap();
        if !awaiting_usage {
            snapshot["usage"]["input_tokens"] = 10.into();
            snapshot["usage"]["output_tokens"] = 5.into();
            snapshot["awaiting_usage"] = false.into();
            store
                .record_text_provider_finish_with_budget(
                    "model-before-restart",
                    "scheduled",
                    FIRST,
                    execution.state_version,
                    codeagent_plugin_session_management::storage::ProviderCallResult::Failed(
                        "resource_exhausted",
                    ),
                    &snapshot.to_string(),
                )
                .unwrap();
        }
        drop(active);
        let state = ServerState::try_with_storage(SqliteStore::open(&path).unwrap()).unwrap();
        let turn = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
        let resume = Request::post(format!("/api/v1/turns/{FIRST}/resume"))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "request_id": "recorded-retry", "idempotency_key": "recorded-retry",
                    "state_version": turn.state_version,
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
        let tokens = Arc::new(Mutex::new(Vec::new()));
        let scheduler = TurnScheduler::new(CapacityProbe(tokens.clone()), TextGate);
        let (stop, signal) = watch::channel(false);
        let running = state.clone();
        let task = tokio::spawn(async move {
            scheduler
                .run(
                    running,
                    SchedulerSettings::from(&Profile::default().runtime),
                    signal,
                )
                .await
                .unwrap();
        });
        let terminal = if awaiting_usage {
            TurnState::Failed
        } else {
            TurnState::Completed
        };
        wait_state(&state, FIRST, terminal).await;
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(
            *tokens.lock().unwrap(),
            expected.into_iter().collect::<Vec<_>>()
        );
    }
}

struct CapacityProbe(Arc<Mutex<Vec<u64>>>);

impl KernelModelProvider for CapacityProbe {
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(IDENTITY)
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        _context: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        self.0.lock().unwrap().push(request.remaining_tokens);
        Ok(ModelReply {
            action: ModelAction::Final("retried".into()),
            usage: ModelUsage::default(),
        })
    }
}
