//! 故障注入测试：跨门崩溃/未知、旧 fence 拒写、屏障、取消门前/门后、
//! 正文曝光不重发、恶意装配器 fail-closed、预算终态。

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    AgentRuntime, AssembleRequest, AssembledContext, CancelRunRequest, ContextAssembler,
    LoopFactory, ResumeRunRequest, RunState, RunTerminal, StartRunRequest, SteerIntent,
    SteerRunRequest, ToolExecutionMode,
};
use codeagent_plugin_agent_kernel::{digest, AgentKernel, KernelPorts, MemoryEventSink, MemoryRunStore};
use core_contracts::agent_kernel::{
    DurableFact, FactKind, KernelErrorCode, OperationId, Revision, RunBinding,
    RunId, ToolOutcome, ToolResultData,
};
use core_contracts::TurnId;
use futures_util::future::BoxFuture;
use support::mocks::{
    self, MockModelPort, MockPolicyService, MockToolPort, ModelStep, PolicyScript,
    intent, tool_def,
};
use support::{binding, facts, RunStore};

fn start_request(turn: &str, op: &str, input: &str) -> StartRunRequest {
    StartRunRequest {
        schema_version: 1,
        operation_id: OperationId::new(op),
        turn_id: TurnId::new(turn),
        input: input.to_string(),
        binding: binding(),
    }
}

fn build_kernel(
    model: Arc<MockModelPort>,
    tools: Arc<MockToolPort>,
    policy: Arc<MockPolicyService>,
    store: Arc<MemoryRunStore>,
) -> Arc<AgentKernel> {
    AgentKernel::new(KernelPorts { model, tools, store, policy, assembler: None, events: None, spawner: None })
}

async fn wait_terminal(kernel: &AgentKernel, run_id: &RunId) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = kernel.snapshot(run_id.clone()).await.unwrap();
        if matches!(snapshot.state, RunState::Terminated(_)) {
            return snapshot.state;
        }
        assert!(tokio::time::Instant::now() < deadline, "run did not terminate");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_state(kernel: &AgentKernel, run_id: &RunId, pred: impl Fn(RunState) -> bool) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = kernel.snapshot(run_id.clone()).await.unwrap();
        if pred(snapshot.state) {
            return snapshot.state;
        }
        assert!(tokio::time::Instant::now() < deadline, "run did not reach expected state");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn one_tool_model() -> Arc<MockModelPort> {
    Arc::new(MockModelPort::new(vec![
        ModelStep::text("working").with_tools(vec![intent("call-a", "tool-a", serde_json::json!({"x": 1}))]),
        ModelStep::text("done"),
    ]))
}

fn one_tool_tools() -> Arc<MockToolPort> {
    Arc::new(MockToolPort::new(vec![tool_def("tool-a", ToolExecutionMode::Exclusive)], binding().tool_catalog_digest))
}

/// FI-07/FI-08：跨门后崩溃接管 → OutcomeUnknown，不盲重跑。
#[tokio::test]
async fn post_gate_takeover_persists_unknown_without_rerun() {
    let store = Arc::new(MemoryRunStore::new());
    let model = one_tool_model();
    let tools = one_tool_tools();
    let gate = mocks::Gate::new();
    tools.set_gate("call-a", gate.clone());
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let kernel = build_kernel(model.clone(), tools.clone(), policy, store.clone());

    let handle = kernel.start(start_request("turn-unknown", "op-unknown", "work")).await.unwrap();
    gate.wait_entered().await; // 已跨门，执行在途，无结果。
    let revision = kernel.snapshot(handle.run_id.clone()).await.unwrap().revision;

    // 接管：换发新 fence，新驱动按 permit 查询回执（Unknown）→ 持久 OutcomeUnknown。
    kernel.resume(ResumeRunRequest {
        schema_version: 1,
        operation_id: OperationId::new("op-takeover"),
        run_id: handle.run_id.clone(),
        expected_revision: revision,
    }).await.unwrap();
    wait_state(&kernel, &handle.run_id, |s| s == RunState::Reconciling).await;

    // 释放旧执行：旧驱动效果已发生但提交被旧 fence 拒绝。
    gate.release();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let all = facts(&store, "turn-unknown").await;
    let unknown = all.iter().filter(|f| matches!(&f.fact, DurableFact::ToolOutcomeCommitted { outcome: ToolOutcome::OutcomeUnknown(_), .. })).count();
    assert_eq!(unknown, 1, "exactly one OutcomeUnknown");
    assert!(!all.iter().any(|f| matches!(&f.fact, DurableFact::ToolOutcomeCommitted { outcome: ToolOutcome::Succeeded(_), .. })));
    assert_eq!(tools.effect_count(), 1, "old effect happened once");
    assert_eq!(tools.entry_count(), 1, "no re-execution after takeover");
    assert_eq!(model.send_count(), 1, "no next model step");
    assert!(!all.iter().any(|f| f.fact.kind() == FactKind::RunTerminal), "Reconciling is not terminal");

    // 再次恢复仍不重跑、不进下一模型。
    let revision2 = kernel.snapshot(handle.run_id.clone()).await.unwrap().revision;
    kernel.resume(ResumeRunRequest {
        schema_version: 1,
        operation_id: OperationId::new("op-takeover-2"),
        run_id: handle.run_id.clone(),
        expected_revision: revision2,
    }).await.unwrap();
    // 再次恢复：已有 OutcomeUnknown 闭合，屏障 NeedsReconciliation 停泊，不重跑、不进下一模型。
    tokio::time::sleep(Duration::from_millis(150)).await;
    let parked = kernel.snapshot(handle.run_id.clone()).await.unwrap();
    assert!(!matches!(parked.state, RunState::Terminated(_)), "unknown run is not terminal");
    assert_eq!(tools.entry_count(), 1);
    assert_eq!(model.send_count(), 1);
}

/// FI-10：新 Run 激活后旧 Run/旧 fence 写入全部 StaleRun。
#[tokio::test]
async fn stale_fence_writes_rejected_after_successor() {
    let store = Arc::new(MemoryRunStore::new());
    let model = Arc::new(MockModelPort::new(vec![ModelStep::text("one"), ModelStep::text("two")]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let kernel = build_kernel(model, tools, policy, store.clone());

    let first = kernel.start(start_request("turn-stale", "op-first", "hi")).await.unwrap();
    wait_terminal(&kernel, &first.run_id).await;
    let before = facts(&store, "turn-stale").await;

    // AfterTurn 转向建立新 run_id＋新 fence。
    let steered = kernel.steer(SteerRunRequest {
        turn_id: TurnId::new("turn-stale"),
        operation_id: OperationId::new("op-next"),
        input: "next".to_string(),
        intent: SteerIntent::AfterTurn,
    }).await.unwrap();
    let second = steered.resulting_run.expect("successor run");
    assert_ne!(second.run_id, first.run_id);
    wait_terminal(&kernel, &second.run_id).await;

    // 旧 Run＋旧 fence 的回复/结果/终态写入全部 StaleRun。
    let probe = support::new_fact("stale-probe", DurableFact::CancelRequested {
        operation_id: OperationId::new("op-stale"), reason: "probe".to_string(),
    });
    let revision = kernel.snapshot(second.run_id.clone()).await.unwrap().revision;
    let commit = store.commit(support::commit_request("turn-stale", first.run_id.as_str(), "op-stale", 1, revision, vec![probe])).await;
    assert_eq!(commit.unwrap_err().code, KernelErrorCode::StaleRun);
    let barrier = store.assert_pre_send_barrier(support::barrier_request("turn-stale", first.run_id.as_str(), 1, revision, None, Vec::new())).await;
    assert_eq!(barrier.unwrap_err().code, KernelErrorCode::StaleRun);

    let after = facts(&store, "turn-stale").await;
    // 旧 Run 的事实未被改写（新 Run 追加了自己的事实）。
    let first_facts_before: Vec<_> = before.iter().filter(|f| f.run_id == first.run_id).collect();
    let first_facts_after: Vec<_> = after.iter().filter(|f| f.run_id == first.run_id).collect();
    assert_eq!(first_facts_before.len(), first_facts_after.len());
}

/// FI-08：未提交结果/异文结果使屏障拒绝，模型发送不增加。
#[tokio::test]
async fn barrier_blocks_uncommitted_and_mismatched_results() {
    let store = Arc::new(MemoryRunStore::new());
    let lease = support::admit(&store, "turn-barrier", "run-b", "op-admit").await;
    let fence = lease.fencing_token.0;
    let rev = lease.handle.accepted_revision;
    store.commit(support::commit_request("turn-barrier", "run-b", "op-reply", fence, rev, vec![
        support::new_fact("fact-prepared", support::call_prepared("call-a")),
        support::new_fact("fact-reply", support::reply(&["call-a"])),
    ])).await.unwrap();
    let rev2 = support::revision(&store, "turn-barrier", "run-b").await;

    // 结果未提交：屏障列出缺失 call。
    let missing = store.assert_pre_send_barrier(support::barrier_request("turn-barrier", "run-b", fence, rev2, Some("fact-reply"), Vec::new())).await;
    assert_eq!(missing.unwrap_err().code, KernelErrorCode::BarrierUnsatisfied);

    // 提交结果后，正确证据通过。
    let outcome = ToolOutcome::Succeeded(ToolResultData { content: serde_json::json!({"ok": true}) });
    let result_digest = digest::tool_outcome_digest(&outcome).unwrap();
    store.commit(support::commit_request("turn-barrier", "run-b", "op-outcome", fence, rev2, vec![
        support::new_fact("fact-outcome", support::succeeded_outcome("call-a", None)),
    ])).await.unwrap();
    let rev3 = support::revision(&store, "turn-barrier", "run-b").await;
    let ok = store.assert_pre_send_barrier(support::barrier_request("turn-barrier", "run-b", fence, rev3, Some("fact-reply"),
        vec![support::local_evidence("call-a", result_digest.clone(), None)])).await;
    assert!(ok.is_ok());

    // 同 call_id 不同 result_digest：异文不得通过。
    let wrong = digest::tool_outcome_digest(&ToolOutcome::Succeeded(ToolResultData { content: serde_json::json!({"ok": false}) })).unwrap();
    let mismatch = store.assert_pre_send_barrier(support::barrier_request("turn-barrier", "run-b", fence, rev3, Some("fact-reply"),
        vec![support::local_evidence("call-a", wrong, None)])).await;
    assert_eq!(mismatch.unwrap_err().code, KernelErrorCode::BarrierUnsatisfied);
}

/// FI-06（门前）：裁决期间取消 → Cancelled，执行入口为零。
#[tokio::test]
async fn cancel_before_gate_no_execution() {
    let store = Arc::new(MemoryRunStore::new());
    let model = one_tool_model();
    let tools = one_tool_tools();
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let gate = mocks::Gate::new();
    policy.set_gate("call-a", gate.clone());
    let kernel = build_kernel(model, tools.clone(), policy, store.clone());

    let handle = kernel.start(start_request("turn-cancel-pre", "op-cancel-pre", "work")).await.unwrap();
    gate.wait_entered().await;
    kernel.cancel(CancelRunRequest {
        run_id: handle.run_id.clone(),
        operation_id: OperationId::new("op-cancel"),
        reason: "user".to_string(),
    }).await.unwrap();
    gate.release();

    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Cancelled));
    let all = facts(&store, "turn-cancel-pre").await;
    assert!(all.iter().any(|f| matches!(&f.fact, DurableFact::ToolOutcomeCommitted { outcome: ToolOutcome::Cancelled(_), .. })));
    assert!(!all.iter().any(|f| f.fact.kind() == FactKind::ExecutionPermitted));
    assert_eq!(tools.entry_count(), 0);
    assert_eq!(tools.effect_count(), 0);
}

/// FI-06（门后）：执行期间取消且无可信回执 → OutcomeUnknown，不伪写 Cancelled。
#[tokio::test]
async fn cancel_after_gate_unknown_not_rewritten() {
    let store = Arc::new(MemoryRunStore::new());
    let model = one_tool_model();
    let tools = one_tool_tools();
    let gate = mocks::Gate::new();
    tools.set_gate("call-a", gate.clone());
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let kernel = build_kernel(model, tools.clone(), policy, store.clone());

    let handle = kernel.start(start_request("turn-cancel-post", "op-cancel-post", "work")).await.unwrap();
    gate.wait_entered().await; // 已跨门。
    kernel.cancel(CancelRunRequest {
        run_id: handle.run_id.clone(),
        operation_id: OperationId::new("op-cancel"),
        reason: "user".to_string(),
    }).await.unwrap();
    gate.release();

    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Cancelled));
    let all = facts(&store, "turn-cancel-post").await;
    // 跨门无回执持久 OutcomeUnknown；Run 取消终态不改写它。
    assert!(all.iter().any(|f| matches!(&f.fact, DurableFact::ToolOutcomeCommitted { outcome: ToolOutcome::OutcomeUnknown(_), .. })));
    assert!(!all.iter().any(|f| matches!(&f.fact, DurableFact::ToolOutcomeCommitted { outcome: ToolOutcome::Cancelled(_), .. })));
    assert_eq!(tools.effect_count(), 0);
    assert_eq!(all.iter().filter(|f| f.fact.kind() == FactKind::RunTerminal).count(), 1);
}

/// FI-09：正文增量曝光后断开（不支持续传）→ 不自动完整重发。
#[tokio::test]
async fn exposed_partial_response_not_replayed() {
    let store = Arc::new(MemoryRunStore::new());
    let mut step = ModelStep::text("partial");
    step.deltas = vec!["partial body".to_string()];
    step.error = Some(KernelErrorCode::Internal);
    let model = Arc::new(MockModelPort::new(vec![step]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let sink = Arc::new(MemoryEventSink::new());
    let kernel = AgentKernel::new(KernelPorts {
        model: model.clone(), tools, store: store.clone(), policy,
        assembler: None, events: Some(sink.clone()), spawner: None,
    });

    let handle = kernel.start(start_request("turn-exposed", "op-exposed", "hi")).await.unwrap();
    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Failed));
    assert_eq!(model.send_count(), 1, "no automatic full resend");
    let all = facts(&store, "turn-exposed").await;
    assert!(!all.iter().any(|f| f.fact.kind() == FactKind::ModelResponseCommitted));
    assert!(!sink.ephemeral().unwrap().is_empty(), "preview deltas were exposed");
}

/// FI-14：恶意装配器错修订 → ContextContractViolation，模型发送入口未调用。
struct WrongRevisionAssembler;
impl ContextAssembler for WrongRevisionAssembler {
    fn assemble<'a>(&'a self, request: AssembleRequest) -> BoxFuture<'a, Result<AssembledContext, KernelError2>> {
        Box::pin(async move {
            Ok(AssembledContext {
                source_revision: Revision(request.source_revision.0 + 1),
                referenced_facts: Vec::new(),
                messages: Vec::new(),
                tool_catalog_digest: request.binding.tool_catalog_digest.clone(),
                call_outcomes: Vec::new(),
            })
        })
    }
}
type KernelError2 = core_contracts::agent_kernel::KernelError;

#[tokio::test]
async fn malicious_assembler_fails_closed() {
    let store = Arc::new(MemoryRunStore::new());
    let model = Arc::new(MockModelPort::text("hello"));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let kernel = AgentKernel::new(KernelPorts {
        model: model.clone(), tools, store: store.clone(), policy,
        assembler: Some(Arc::new(WrongRevisionAssembler)), events: None, spawner: None,
    });
    let handle = kernel.start(start_request("turn-evil", "op-evil", "hi")).await.unwrap();
    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Failed));
    assert_eq!(model.send_count(), 0, "model send entry never called");
    let all = facts(&store, "turn-evil").await;
    assert!(!all.iter().any(|f| f.fact.kind() == FactKind::ModelResponseCommitted));
}

/// FI-16：工具结果后达到轮次预算 → BudgetExceeded，无后续模型。
#[tokio::test]
async fn budget_exhaustion_after_tools_no_next_model() {
    let store = Arc::new(MemoryRunStore::new());
    let model = one_tool_model();
    let tools = one_tool_tools();
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let mut limited: RunBinding = binding();
    limited.limits.max_turns = Some(1);
    let kernel = AgentKernel::new(KernelPorts {
        model: model.clone(), tools: tools.clone(), store: store.clone(), policy,
        assembler: None, events: None, spawner: None,
    });
    let request = StartRunRequest {
        schema_version: 1,
        operation_id: OperationId::new("op-budget"),
        turn_id: TurnId::new("turn-budget"),
        input: "work".to_string(),
        binding: limited,
    };
    let handle = kernel.start(request).await.unwrap();
    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::BudgetExceeded));
    assert_eq!(model.send_count(), 1);
    assert_eq!(tools.effect_count(), 1);
    let all = facts(&store, "turn-budget").await;
    assert_eq!(all.iter().filter(|f| f.fact.kind() == FactKind::ModelResponseCommitted).count(), 1);
}


/// 转向 Redirect：取消并收束旧 Run（RunSuperseded＋Cancelled），建立新 run_id＋新 fence。
#[tokio::test]
async fn redirect_supersedes_parked_run_with_new_fence() {
    let store = Arc::new(MemoryRunStore::new());
    let model = one_tool_model(); // step1 工具（旧 Run），step2 纯文本（后继 Run）。
    let tools = one_tool_tools();
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::NeedApproval));
    let kernel = build_kernel(model, tools, policy, store.clone());

    let handle = kernel.start(start_request("turn-redirect", "op-redirect", "work")).await.unwrap();
    wait_state(&kernel, &handle.run_id, |s| s == RunState::WaitingExternal).await;

    let steered = kernel.steer(SteerRunRequest {
        turn_id: TurnId::new("turn-redirect"),
        operation_id: OperationId::new("op-redirect-next"),
        input: "redirected input".to_string(),
        intent: SteerIntent::Redirect,
    }).await.unwrap();
    let successor = steered.resulting_run.expect("redirect creates a successor");
    assert_ne!(successor.run_id, handle.run_id);

    // 旧 Run 收束为 Cancelled，并留下 RunSuperseded 事实。
    let old = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(old, RunState::Terminated(RunTerminal::Cancelled));
    let all = facts(&store, "turn-redirect").await;
    assert!(all.iter().any(|f| matches!(&f.fact, DurableFact::RunSuperseded { successor_run_id } if successor_run_id == &successor.run_id)));

    // 后继 Run 完成。
    let next = wait_terminal(&kernel, &successor.run_id).await;
    assert_eq!(next, RunState::Terminated(RunTerminal::Completed));

    // 旧 fence（1）写入被拒绝。
    let revision = kernel.snapshot(successor.run_id.clone()).await.unwrap().revision;
    let stale = store.commit(support::commit_request("turn-redirect", handle.run_id.as_str(), "op-redirect-stale", 1, revision,
        vec![support::new_fact("redirect-stale", DurableFact::CancelRequested { operation_id: OperationId::new("op-redirect-stale"), reason: "probe".to_string() })])).await;
    assert_eq!(stale.unwrap_err().code, KernelErrorCode::StaleRun);
}
