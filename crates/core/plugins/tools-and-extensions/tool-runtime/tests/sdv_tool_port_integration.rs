//! SDV integration: the ToolPort adapter (PR-3) executes only under a permit
//! minted by the PR-4 SqliteRunStore commit gate after the PR-2 PolicyService
//! mirrors a one-shot Allow grant. The full prepare -> decide -> gate -> execute
//! -> receipt chain binds identical call/args/tool-binding digests end to end
//! (ports.md 3.1, commit_and_recovery.md 3.1/3.2, adapters_and_migration.md 3.3).

#[path = "support/kernel_tool.rs"]
mod kernel_tool;
#[path = "support/runtime.rs"]
mod runtime;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::agent_kernel::{
    ExecutionGrantMirrorWriter, LoadRun, PolicyDecision, PolicyService, PreparedToolCall,
    ReceiptQueryResult, RunStore, ToolPort,
};
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityGateway, RiskLevel};
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    KernelPolicyAdapter, KernelPolicyAssembly, MemoryApprovalLedger, ToolCapability,
};
use codeagent_plugin_tool_runtime::kernel_tool_port::SqliteReceiptStore;
use core_contracts::TurnId;
use core_contracts::agent_kernel::{
    Digest, ExecutionPermit, KernelError, KernelErrorCode, RunId, ToolOutcome,
};
use kernel_tool::*;
use runtime::{Fixture, raw_text, tool};
use tool_execution_contracts::{ToolDefinition, ToolExecutor};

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

fn policy_gateway(allow: bool) -> Arc<Mutex<CapabilityGateway>> {
    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    if allow {
        gateway
            .lock()
            .unwrap()
            .register_permissions("tool-plugin", ["tool-exec".to_string()]);
    }
    gateway
}

/// The PR-2 PolicyService over the same store the gate reads, so the Allow grant
/// mirror is durable before the gate consumes it.
fn policy_adapter(
    store: Arc<SqliteRunStore>,
    tool_binding_digest: &str,
    allow: bool,
) -> KernelPolicyAdapter {
    let mut tools = BTreeMap::new();
    tools.insert(
        tool_binding_digest.to_string(),
        ToolCapability {
            plugin_id: "tool-plugin".to_string(),
            plugin_version: "1".to_string(),
            capability: "tool-exec".to_string(),
            action: "execute".to_string(),
            permissions: BTreeSet::from(["tool-exec".to_string()]),
            risk: RiskLevel::Low,
        },
    );
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store;
    KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: policy_gateway(allow),
        ledger: Arc::new(MemoryApprovalLedger::new()),
        writer,
        tools,

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    })
}

/// Drives prepare -> commit facts -> decide -> mirror -> gate, returning the
/// real RunStore-issued permit. A non-Allow decision yields CallNotApproved.
async fn approved_permit(
    store: Arc<SqliteRunStore>,
    port: &impl ToolPort,
    catalog_digest: Digest,
    allow: bool,
) -> Result<(PreparedToolCall, ExecutionPermit), KernelError> {
    let prepared = port
        .prepare_and_gate(prepare_request(
            "turn-1",
            "run-1",
            "call-1",
            "echo-tool",
            serde_json::json!({"x": 1}),
            catalog_digest.clone(),
        ))
        .await?;
    let lease = admit(store.as_ref(), "turn-1", "run-1", catalog_digest.clone()).await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-reply",
            lease.fencing_token.0,
            lease.handle.accepted_revision,
            catalog_digest.clone(),
            vec![
                new_fact("fact-prepared", call_prepared_fact(&prepared)),
                new_fact("fact-reply", reply_fact(&prepared)),
            ],
        ))
        .await?;
    let policy = policy_adapter(store.clone(), &prepared.tool_binding_digest.value, allow);
    let grant = match policy.decide(decision_request(&prepared)).await? {
        PolicyDecision::Allow(grant) => grant,
        other => {
            return Err(KernelError::new(
                KernelErrorCode::CallNotApproved,
                format!("expected Allow, got {other:?}"),
            ));
        }
    };
    let revision = store
        .load(LoadRun {
            turn_id: TurnId::new("turn-1"),
            run_id: RunId::new("run-1"),
        })
        .await?
        .revision;
    let permit = store
        .open_execution_gate(gate_request(
            &prepared,
            grant.grant_id.as_str(),
            "op-gate",
            lease.fencing_token.0,
            revision,
            catalog_digest.clone(),
        ))
        .await?;
    Ok((prepared, permit))
}

#[tokio::test]
async fn full_allow_gate_execute_chain_confirms_receipt() {
    let db = temp_db();
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture::new(8).await;
    fixture.register(counting_tool(counter.clone()));
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let receipts = Arc::new(SqliteReceiptStore::open(db.receipt_path()).unwrap());
    let port = assemble(
        &fixture,
        audit_pure(&["echo-tool"]),
        catalog.clone(),
        receipts,
    );
    let store = Arc::new(SqliteRunStore::open(db.path()).unwrap());

    let (prepared, permit) = approved_permit(store, &port, catalog.digest.clone(), true)
        .await
        .unwrap();
    assert_eq!(permit.args_digest, prepared.args_digest);
    assert_eq!(permit.tool_binding_digest, prepared.tool_binding_digest);
    assert_eq!(counter.load(Ordering::SeqCst), 0);

    let report = port
        .commit_and_execute(execute_request(prepared.clone(), permit.clone()))
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert!(matches!(report.receipt.outcome, ToolOutcome::Succeeded(_)));
    assert_eq!(report.receipt.permit_id, permit.permit_id);

    let query = port
        .query_receipt(receipt_query("call-1", permit.permit_id.as_str()))
        .await
        .unwrap();
    assert!(matches!(query, ReceiptQueryResult::Confirmed(_)));

    let replay = port
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap();
    assert_eq!(replay.receipt, report.receipt);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn policy_deny_never_opens_a_gate_or_executes() {
    let db = temp_db();
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture::new(8).await;
    fixture.register(counting_tool(counter.clone()));
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let receipts = Arc::new(SqliteReceiptStore::open(db.receipt_path()).unwrap());
    let port = assemble(
        &fixture,
        audit_pure(&["echo-tool"]),
        catalog.clone(),
        receipts,
    );
    let store = Arc::new(SqliteRunStore::open(db.path()).unwrap());

    let error = approved_permit(store, &port, catalog.digest.clone(), false)
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::CallNotApproved);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    let query = port
        .query_receipt(receipt_query("call-1", "permit-1"))
        .await
        .unwrap();
    assert!(matches!(query, ReceiptQueryResult::Unknown));
}

#[tokio::test]
async fn real_permit_receipt_survives_restart() {
    let db = temp_db();
    let counter = Arc::new(AtomicUsize::new(0));
    let (prepared, permit, receipt) = {
        let fixture = Fixture::new(8).await;
        fixture.register(counting_tool(counter.clone()));
        let catalog = catalog(vec![view("echo-tool", object_schema())]);
        let receipts = Arc::new(SqliteReceiptStore::open(db.receipt_path()).unwrap());
        let port = assemble(
            &fixture,
            audit_pure(&["echo-tool"]),
            catalog.clone(),
            receipts,
        );
        let store = Arc::new(SqliteRunStore::open(db.path()).unwrap());
        let (prepared, permit) = approved_permit(store, &port, catalog.digest.clone(), true)
            .await
            .unwrap();
        let report = port
            .commit_and_execute(execute_request(prepared.clone(), permit.clone()))
            .await
            .unwrap();
        (prepared, permit, report.receipt)
    };
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    let counter2 = Arc::new(AtomicUsize::new(0));
    let fixture2 = Fixture::new(8).await;
    fixture2.register(counting_tool(counter2.clone()));
    let catalog2 = catalog(vec![view("echo-tool", object_schema())]);
    let receipts2 = Arc::new(SqliteReceiptStore::open(db.receipt_path()).unwrap());
    let port2 = assemble(&fixture2, audit_pure(&["echo-tool"]), catalog2, receipts2);
    let query = port2
        .query_receipt(receipt_query("call-1", permit.permit_id.as_str()))
        .await
        .unwrap();
    match query {
        ReceiptQueryResult::Confirmed(found) => assert_eq!(found, receipt),
        other => panic!("expected Confirmed after restart, got {other:?}"),
    }
    let replay = port2
        .commit_and_execute(execute_request(prepared, permit))
        .await
        .unwrap();
    assert_eq!(replay.receipt, receipt);
    assert_eq!(counter2.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn publishes_tool_port_service_and_retires_cleanly() {
    use agent_runtime_contracts::agent_kernel::AgentKernelToolPortService;
    use codeagent_plugin_tool_runtime::{KernelToolPortConfig, KernelToolPortPlugin};

    let db = temp_db();
    let counter = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture::new(8).await;
    fixture.register(counting_tool(counter.clone()));
    let catalog = catalog(vec![view("echo-tool", object_schema())]);
    let config = KernelToolPortConfig {
        ownership: Default::default(),
        hook_audit: audit_pure(&["echo-tool"]),
        catalog: catalog.tools.clone(),
        receipt_path: db.receipt_path(),
        context: context_factory(&fixture),
    };
    let fiber = fixture
        .context
        .plugin(KernelToolPortPlugin, config)
        .await
        .unwrap();
    let service = fixture.context.get::<AgentKernelToolPortService>().unwrap();
    let digest = catalog.digest.clone();
    let prepared = service
        .call_async(|svc, _| async move {
            svc.api
                .prepare_and_gate(prepare_request(
                    "turn-1",
                    "run-1",
                    "call-1",
                    "echo-tool",
                    serde_json::json!({"x": 1}),
                    digest,
                ))
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prepared.tool_name, "echo-tool");
    // Publishing the service does not enter the tool body.
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    fiber.dispose().await.unwrap();
}
