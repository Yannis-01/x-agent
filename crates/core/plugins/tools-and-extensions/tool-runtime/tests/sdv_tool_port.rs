//! SDV: the AgentKernel ToolPort adapter splits side-effect-free preparation
//! from permit-gated execution, accepts each permit at most once, persists
//! trustworthy receipts across restarts and fails closed for unclassified hooks
//! (ports.md 4.4, adapters_and_migration.md 3.3/3.4, commit_and_recovery.md 3.6).

#[path = "support/kernel_tool.rs"]
mod kernel_tool;
#[path = "support/runtime.rs"]
mod runtime;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    ExecuteToolCall, ReceiptQueryResult, ToolCatalogQuery, ToolPort,
};
use codeagent_plugin_tool_runtime::kernel_tool_port::{
    FrozenCatalog, HookDisposition, KernelToolPort, SqliteReceiptStore, ToolHookAudit,
    ToolHookClassification,
};
use codeagent_plugin_tool_runtime::{
    ToolAskHandlerConfig, ToolAskHandlerPlugin, ToolBeforePolicyConfig, ToolBeforePolicyPlugin,
};
use core_contracts::CancellationToken;
use core_contracts::agent_kernel::{KernelErrorCode, ToolOutcome};
use kernel_tool::*;
use runtime::{Fixture, name, raw_text, tool};
use tokio::sync::Notify;
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ToolAskRoute, ToolDefinition, ToolExecutor, ToolPolicyId,
    ToolRuntimeError,
};

fn counting_tool(counter: Arc<AtomicUsize>) -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(move |_execution| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(raw_text("ok"))
        })
    });
    tool("echo-tool", executor)
}

fn blocking_tool(release: Arc<Notify>, counter: Arc<AtomicUsize>) -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(move |_execution| {
        let release = release.clone();
        let counter = counter.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            release.notified().await;
            Ok(raw_text("done"))
        })
    });
    tool("echo-tool", executor)
}

fn cancelling_tool(started: Arc<Notify>, counter: Arc<AtomicUsize>) -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(move |execution| {
        let started = started.clone();
        let counter = counter.clone();
        let token = execution
            .prepared()
            .context()
            .request()
            .cancellation_token
            .clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            started.notify_one();
            token.cancelled().await;
            Err(ToolRuntimeError::Cancelled)
        })
    });
    tool("echo-tool", executor)
}

async fn fixture_with(definition: ToolDefinition) -> Fixture {
    let fixture = Fixture::new(8).await;
    fixture.register(definition);
    fixture
}

fn assemble_pure(
    fixture: &Fixture,
    receipts: Arc<SqliteReceiptStore>,
) -> (KernelToolPort, FrozenCatalog) {
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let port = assemble(
        fixture,
        audit_pure(&["echo-tool"]),
        catalog.clone(),
        receipts,
    );
    (port, catalog)
}

#[tokio::test]
async fn prepare_is_side_effect_free_and_freezes_arguments() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);

    let request = prepare_request(
        "turn-1",
        "run-1",
        "call-1",
        "echo-tool",
        serde_json::json!({"x": 1}),
        catalog.digest.clone(),
    );
    let prepared = port.prepare_and_gate(request).await.unwrap();
    // The tool body never entered during preparation.
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(prepared.final_args, serde_json::json!({"x": 1}));
    assert_eq!(prepared.tool_name, "echo-tool");
    prepared.args_digest.validate().unwrap();
    prepared.tool_binding_digest.validate().unwrap();
    // No receipt exists before the gate is crossed.
    let query = port
        .query_receipt(receipt_query("call-1", "permit-1"))
        .await
        .unwrap();
    assert!(matches!(query, ReceiptQueryResult::Unknown));
}

#[tokio::test]
async fn prepare_fails_closed_for_unclassified_tool() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    // Empty audit: the tool is unclassified.
    let port = assemble(&fixture, ToolHookAudit::new(), catalog.clone(), receipts);
    let request = prepare_request(
        "turn-1",
        "run-1",
        "call-1",
        "echo-tool",
        serde_json::json!({}),
        catalog.digest.clone(),
    );
    let error = port.prepare_and_gate(request).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::IncompatibleService);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn prepare_fails_closed_for_permission_bearing_hooks() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let audit = ToolHookAudit::new().classify(
        name("echo-tool"),
        ToolHookClassification {
            before: HookDisposition::MigratedToPolicy,
            ask: HookDisposition::Absent,
            guards: HookDisposition::Absent,
            legacy_permission_path: false,
        },
    );
    let port = assemble(&fixture, audit, catalog.clone(), receipts);
    let request = prepare_request(
        "turn-1",
        "run-1",
        "call-1",
        "echo-tool",
        serde_json::json!({}),
        catalog.digest.clone(),
    );
    let error = port.prepare_and_gate(request).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::IncompatibleService);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn legacy_permission_path_passes_the_audit_gate_without_running_the_tool() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    // Registered on the legacy permission path: the audit gate lets the call
    // through to preparation. Preparation itself never runs the tool body;
    // the Before → Ask → Guards waterfall runs only after commit.
    let audit = ToolHookAudit::new().legacy_permission_path(name("echo-tool"));
    let port = assemble(&fixture, audit, catalog.clone(), receipts);
    let request = prepare_request(
        "turn-1",
        "run-1",
        "call-1",
        "echo-tool",
        serde_json::json!({}),
        catalog.digest.clone(),
    );
    let prepared = port
        .prepare_and_gate(request)
        .await
        .expect("audit gate admits a legacy-permission tool");
    assert_eq!(prepared.call_id.as_str(), "call-1");
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn legacy_permission_path_executes_only_after_the_permit() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let audit = ToolHookAudit::new().legacy_permission_path(name("echo-tool"));
    let port = assemble(&fixture, audit, catalog.clone(), receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "prepare must not run the tool"
    );
    let permit = mint_permit(&prepared, "permit-legacy-1");
    let report = port
        .commit_and_execute(execute_request(prepared.clone(), permit))
        .await
        .expect("permitted call executes through the runtime waterfall");
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert_eq!(report.receipt.call_id.as_str(), "call-1");
    assert!(matches!(report.receipt.outcome, ToolOutcome::Succeeded(_)));
}

/// 沿用原有权限流程的工具：准备阶段既不执行也不询问；内核许可放行后，工具运行时
/// 按 Before → Ask 的原有顺序裁决。
async fn ask_then_commit(resolution: AskResolution) -> (usize, usize, ToolOutcome) {
    let counter = Arc::new(AtomicUsize::new(0));
    let asks = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture::new(8).await;
    let policy = ToolPolicyId::new();
    // 执行前检查：这一次调用需要询问用户。
    fixture
        .context
        .plugin(
            ToolBeforePolicyPlugin,
            ToolBeforePolicyConfig {
                id: policy.clone(),
                scope: fixture.authority.root_scope(),
                priority: 0,
                middleware: Vec::new(),
                evaluator: Arc::new(|_| {
                    Box::pin(async {
                        Ok(PreToolDecision::Ask {
                            reason: "needs approval".into(),
                        })
                    })
                }),
            },
        )
        .await
        .unwrap();
    // 询问用户：由测试决定答复。
    let answer = Arc::new(resolution);
    fixture
        .context
        .plugin(
            ToolAskHandlerPlugin,
            ToolAskHandlerConfig {
                scope: fixture.authority.root_scope(),
                priority: 0,
                handler: {
                    let asks = Arc::clone(&asks);
                    let answer = Arc::clone(&answer);
                    Arc::new(move |_| {
                        asks.fetch_add(1, Ordering::SeqCst);
                        let answer = Arc::clone(&answer);
                        Ok(ToolAskRoute::Handle(Box::pin(async move {
                            Ok((*answer).clone())
                        })))
                    })
                },
                middleware: Vec::new(),
            },
        )
        .await
        .unwrap();
    fixture.register(counting_tool(counter.clone()).with_required_before(vec![policy]));
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let audit = ToolHookAudit::new().legacy_permission_path(name("echo-tool"));
    let port = assemble(&fixture, audit, catalog.clone(), receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "prepare must not run the tool"
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        0,
        "prepare must not ask the user"
    );
    let permit = mint_permit(&prepared, "permit-ask-1");
    let report = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap();
    (
        counter.load(Ordering::SeqCst),
        asks.load(Ordering::SeqCst),
        report.receipt.outcome,
    )
}

#[tokio::test]
async fn legacy_permission_path_asks_the_user_and_a_rejection_never_runs_the_tool() {
    let (ran, asks, outcome) = ask_then_commit(AskResolution::Rejected {
        reason: "denied by user".into(),
    })
    .await;
    assert_eq!(asks, 1, "the user is asked exactly once");
    assert_eq!(ran, 0, "a rejected call never runs the tool");
    assert!(
        matches!(outcome, ToolOutcome::Denied { .. }),
        "got {outcome:?}"
    );
}

#[tokio::test]
async fn legacy_permission_path_asks_the_user_and_an_approval_runs_the_tool_once() {
    let (ran, asks, outcome) = ask_then_commit(AskResolution::Allow).await;
    assert_eq!(asks, 1, "the user is asked exactly once");
    assert_eq!(ran, 1, "an approved call runs the tool exactly once");
    assert!(
        matches!(outcome, ToolOutcome::Succeeded(_)),
        "got {outcome:?}"
    );
}

#[tokio::test]
async fn prepare_rejects_catalog_digest_drift() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, _catalog) = assemble_pure(&fixture, receipts);
    let request = prepare_request(
        "turn-1",
        "run-1",
        "call-1",
        "echo-tool",
        serde_json::json!({}),
        test_digest("other-catalog"),
    );
    let error = port.prepare_and_gate(request).await.unwrap_err();
    assert_eq!(error.code, KernelErrorCode::BindingChanged);
}

#[tokio::test]
async fn commit_rejects_drifted_arguments_digest() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let mut permit = mint_permit(&prepared, "permit-1");
    permit.args_digest = test_digest("drifted-args");
    let error = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ArgumentsChanged);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn commit_rejects_mismatched_permit_identity() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let mut permit = mint_permit(&prepared, "permit-1");
    permit.call_id = core_contracts::agent_kernel::CallId::new("other-call");
    let error = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::PermitInvalid);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn commit_executes_once_and_confirms_receipt() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let permit = mint_permit(&prepared, "permit-1");
    let report = port
        .commit_and_execute(execute_request(prepared.clone(), permit))
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert_eq!(report.receipt.call_id.as_str(), "call-1");
    assert_eq!(report.receipt.permit_id.as_str(), "permit-1");
    assert!(matches!(report.receipt.outcome, ToolOutcome::Succeeded(_)));
    report.receipt.receipt_digest.validate().unwrap();
    let query = port
        .query_receipt(receipt_query("call-1", "permit-1"))
        .await
        .unwrap();
    match query {
        ReceiptQueryResult::Confirmed(receipt) => assert_eq!(receipt, report.receipt),
        other => panic!("expected Confirmed, got {other:?}"),
    }
}

#[tokio::test]
async fn permit_replay_returns_original_receipt_without_reexecution() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let permit = mint_permit(&prepared, "permit-1");
    let first = port
        .commit_and_execute(execute_request(prepared.clone(), permit.clone()))
        .await
        .unwrap();
    let replay = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap();
    assert_eq!(replay.receipt, first.receipt);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn permit_replay_while_pending_is_consumed() {
    let counter = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let fixture = fixture_with(blocking_tool(release.clone(), counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let permit = mint_permit(&prepared, "permit-1");
    let port = Arc::new(port);
    let worker = {
        let port = port.clone();
        let prepared = prepared.clone();
        let permit = permit.clone();
        tokio::spawn(async move {
            port.commit_and_execute(execute_request(prepared, permit))
                .await
        })
    };
    // Wait until the acceptance is durable and in flight.
    let pending = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                port.query_receipt(receipt_query("call-1", "permit-1"))
                    .await
                    .unwrap(),
                ReceiptQueryResult::Pending
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    pending.unwrap();
    let replay = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap_err();
    assert_eq!(replay.code, KernelErrorCode::PermitConsumed);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    release.notify_one();
    let report = worker.await.unwrap().unwrap();
    assert!(matches!(report.receipt.outcome, ToolOutcome::Succeeded(_)));
}

#[tokio::test]
async fn crossed_gate_without_trustworthy_receipt_stays_unknown() {
    let counter = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let fixture = fixture_with(cancelling_tool(started.clone(), counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let permit = mint_permit(&prepared, "permit-1");
    let cancel = CancellationToken::new();
    let request = ExecuteToolCall {
        prepared: prepared.clone(),
        permit: permit.clone(),
        idempotency_key: None,
        cancellation: cancel.clone(),
    };
    let port = Arc::new(port);
    let worker = {
        let port = port.clone();
        tokio::spawn(async move { port.commit_and_execute(request).await })
    };
    started.notified().await;
    cancel.cancel();
    let error = worker.await.unwrap().unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ReceiptUnavailable);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    // Unknown never means not-executed; a replay never re-enters the body.
    let query = port
        .query_receipt(receipt_query("call-1", "permit-1"))
        .await
        .unwrap();
    assert!(matches!(query, ReceiptQueryResult::Unknown));
    let replay = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap_err();
    assert_eq!(replay.code, KernelErrorCode::PermitConsumed);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn receipt_survives_restart_and_dedups_reexecution() {
    let db = temp_db();
    let counter = Arc::new(AtomicUsize::new(0));
    let (prepared, permit, first_receipt) = {
        let fixture = fixture_with(counting_tool(counter.clone())).await;
        let receipts = Arc::new(SqliteReceiptStore::open(db.receipt_path()).unwrap());
        let (port, catalog) = assemble_pure(&fixture, receipts);
        let prepared = port
            .prepare_and_gate(prepare_request(
                "turn-1",
                "run-1",
                "call-1",
                "echo-tool",
                serde_json::json!({"x": 1}),
                catalog.digest.clone(),
            ))
            .await
            .unwrap();
        let permit = mint_permit(&prepared, "permit-1");
        let report = port
            .commit_and_execute(execute_request(prepared.clone(), permit.clone()))
            .await
            .unwrap();
        (prepared, permit, report.receipt)
    };
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // A new generation over the same durable receipt store.
    let counter2 = Arc::new(AtomicUsize::new(0));
    let fixture2 = fixture_with(counting_tool(counter2.clone())).await;
    let receipts2 = Arc::new(SqliteReceiptStore::open(db.receipt_path()).unwrap());
    let (port2, _catalog) = assemble_pure(&fixture2, receipts2);
    let query = port2
        .query_receipt(receipt_query("call-1", "permit-1"))
        .await
        .unwrap();
    match query {
        ReceiptQueryResult::Confirmed(receipt) => assert_eq!(receipt, first_receipt),
        other => panic!("expected Confirmed after restart, got {other:?}"),
    }
    // Replaying the permit after restart returns the original receipt and never
    // re-enters the tool body of the new generation.
    let replay = port2
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap();
    assert_eq!(replay.receipt, first_receipt);
    assert_eq!(counter2.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn catalog_returns_the_frozen_snapshot() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let receipts = Arc::new(SqliteReceiptStore::open_in_memory().unwrap());
    let (port, catalog) = assemble_pure(&fixture, receipts);
    let snapshot = port
        .catalog(ToolCatalogQuery {
            run_id: core_contracts::agent_kernel::RunId::new("run-1"),
        })
        .await
        .unwrap();
    assert_eq!(snapshot.catalog_digest, catalog.digest);
    assert_eq!(snapshot.tools.len(), 1);
    assert_eq!(snapshot.tools[0].tool_name, "echo-tool");
    assert_eq!(snapshot.run_id.as_str(), "run-1");
}

#[tokio::test]
async fn repeated_call_ids_in_different_runs_keep_distinct_preparations_and_receipts() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let (port, catalog) = assemble_pure(
        &fixture,
        Arc::new(SqliteReceiptStore::open_in_memory().unwrap()),
    );
    let first = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let second = port
        .prepare_and_gate(prepare_request(
            "turn-2",
            "run-2",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 2}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    for (prepared, id) in [(first, "permit-1"), (second, "permit-2")] {
        let permit = mint_permit(&prepared, id);
        let report = port
            .commit_and_execute(execute_request(prepared, permit))
            .await
            .unwrap();
        assert!(matches!(report.receipt.outcome, ToolOutcome::Succeeded(_)));
    }
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    let missing = port
        .query_receipt(receipt_query("call-1", "missing-permit"))
        .await
        .unwrap();
    assert!(
        matches!(missing, ReceiptQueryResult::Unknown),
        "another Run's receipt cannot establish this permit's outcome"
    );
}

#[tokio::test]
async fn replacing_a_before_policy_after_prepare_cannot_inherit_its_allow() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture::new(8).await;
    let policy = ToolPolicyId::new();
    let first = fixture
        .context
        .plugin(
            ToolBeforePolicyPlugin,
            ToolBeforePolicyConfig {
                id: policy.clone(),
                scope: fixture.authority.root_scope(),
                priority: 0,
                middleware: Vec::new(),
                evaluator: Arc::new(|_| Box::pin(async { Ok(PreToolDecision::Allow) })),
            },
        )
        .await
        .unwrap();
    fixture.register(counting_tool(counter.clone()).with_required_before(vec![policy.clone()]));
    let (port, catalog) = assemble_pure(
        &fixture,
        Arc::new(SqliteReceiptStore::open_in_memory().unwrap()),
    );
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({}),
            catalog.digest,
        ))
        .await
        .unwrap();
    first.dispose().await.unwrap();
    let _replacement = fixture
        .context
        .plugin(
            ToolBeforePolicyPlugin,
            ToolBeforePolicyConfig {
                id: policy,
                scope: fixture.authority.root_scope(),
                priority: 0,
                middleware: Vec::new(),
                evaluator: Arc::new(|_| {
                    Box::pin(async {
                        Ok(PreToolDecision::Deny {
                            code: None,
                            reason: "revoked".into(),
                        })
                    })
                }),
            },
        )
        .await
        .unwrap();
    let permit = mint_permit(&prepared, "permit-replaced-policy");
    let _ = port
        .commit_and_execute(execute_request(prepared, permit))
        .await;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "a new producer cannot validate an old verdict"
    );
}

#[tokio::test]
async fn replaced_preparation_cannot_execute_using_an_old_arguments_grant() {
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with(counting_tool(counter.clone())).await;
    let (port, catalog) = assemble_pure(
        &fixture,
        Arc::new(SqliteReceiptStore::open_in_memory().unwrap()),
    );
    let original = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog.digest.clone(),
        ))
        .await
        .unwrap();
    let _replacement = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 2}),
            catalog.digest,
        ))
        .await
        .unwrap();
    let permit = mint_permit(&original, "permit-original");
    let error = port
        .commit_and_execute(execute_request(original, permit))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::ArgumentsChanged);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}
