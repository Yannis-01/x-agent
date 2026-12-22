//! 黄金测试：最小装配（MemoryRunStore＋mock 端口），无工作目录/产品插件。
//!
//! 覆盖 AK-AC-02（纯文本单轮、两轮并发工具）与 AK-AC-04（审批恢复）。

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    AgentRuntime, LoopFactory, ResumeRunRequest, RunState, RunTerminal, StartRunRequest,
    ToolExecutionMode,
};
use codeagent_plugin_agent_kernel::{AgentKernel, KernelPorts, MemoryRunStore};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{
    CallId, DurableFact, FactEnvelope, FactKind, FencingToken, OperationId, RunId,
};
use support::mocks::{
    self, MockModelPort, MockPolicyService, MockToolPort, ModelStep, PolicyScript, Rendezvous,
    intent, tool_def,
};
use support::{RunStore, binding, facts};

fn build_kernel(
    model: Arc<MockModelPort>,
    tools: Arc<MockToolPort>,
    policy: Arc<MockPolicyService>,
    store: Arc<MemoryRunStore>,
) -> Arc<AgentKernel> {
    AgentKernel::new(KernelPorts {
        model,
        tools,
        store,
        policy,
        assembler: None,
        events: None,
        spawner: None,

        hooks: None,
        host_context: None,
        host_contexts: None,
    })
}

fn start_request(turn: &str, op: &str, input: &str) -> StartRunRequest {
    StartRunRequest {
        schema_version: 1,
        operation_id: OperationId::new(op),
        turn_id: TurnId::new(turn),
        input: input.to_string(),
        binding: binding(),
    }
}

async fn wait_terminal(kernel: &AgentKernel, run_id: &RunId) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = kernel.snapshot(run_id.clone()).await.unwrap();
        if matches!(snapshot.state, RunState::Terminated(_)) {
            return snapshot.state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not terminate in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_state(
    kernel: &AgentKernel,
    run_id: &RunId,
    pred: impl Fn(RunState) -> bool,
) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = kernel.snapshot(run_id.clone()).await.unwrap();
        if pred(snapshot.state) {
            return snapshot.state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not reach the expected state"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn fact_kinds(facts: &[core_contracts::agent_kernel::FactEnvelope]) -> Vec<FactKind> {
    facts.iter().map(|f| f.fact.kind()).collect()
}

// covers: AK-F-008, AK-F-010
#[tokio::test]
async fn unavailable_pre_gate_preparation_waits_then_resumes_without_unknown_effect() {
    use std::sync::atomic::Ordering;
    let store = Arc::new(MemoryRunStore::new());
    let model = Arc::new(MockModelPort::new(vec![
        ModelStep::text("approve").with_tools(vec![intent(
            "call-a",
            "tool-a",
            serde_json::json!({"x":1}),
        )]),
        ModelStep::text("done"),
    ]));
    let tools = Arc::new(MockToolPort::new(
        vec![tool_def("tool-a", ToolExecutionMode::Exclusive)],
        binding().tool_catalog_digest,
    ));
    let policy = Arc::new(MockPolicyService::new(
        store.clone(),
        PolicyScript::NeedApproval,
    ));
    let kernel = build_kernel(model, tools.clone(), policy.clone(), store.clone());
    let handle = kernel
        .start(start_request("turn-restore", "op-restore", "input"))
        .await
        .unwrap();
    wait_state(&kernel, &handle.run_id, |state| {
        state == RunState::WaitingExternal
    })
    .await;
    tools.preparation_available.store(false, Ordering::SeqCst);
    policy.deliver_approval("approval-call-a", mocks::ApprovalAnswer::Approve);
    let revision = kernel
        .snapshot(handle.run_id.clone())
        .await
        .unwrap()
        .revision;
    kernel
        .resume(ResumeRunRequest {
            schema_version: 1,
            operation_id: OperationId::new("resume-unavailable"),
            run_id: handle.run_id.clone(),
            expected_revision: revision,
        })
        .await
        .unwrap();
    wait_state(&kernel, &handle.run_id, |state| {
        state == RunState::Suspended
    })
    .await;
    let history = facts(store.as_ref(), "turn-restore").await;
    assert!(
        history
            .iter()
            .any(|fact| fact.fact.kind() == FactKind::ApprovalResolved)
    );
    assert!(
        history
            .iter()
            .any(|fact| fact.fact.kind() == FactKind::PreparationDeferred)
    );
    assert!(!history.iter().any(|fact| matches!(
        fact.fact.kind(),
        FactKind::ExecutionPermitted | FactKind::ToolOutcomeCommitted | FactKind::RunTerminal
    )));
    assert_eq!(tools.effect_count(), 0);
    tools.preparation_available.store(true, Ordering::SeqCst);
    let revision = kernel
        .snapshot(handle.run_id.clone())
        .await
        .unwrap()
        .revision;
    kernel
        .resume(ResumeRunRequest {
            schema_version: 1,
            operation_id: OperationId::new("resume-restored"),
            run_id: handle.run_id.clone(),
            expected_revision: revision,
        })
        .await
        .unwrap();
    assert_eq!(
        wait_terminal(&kernel, &handle.run_id).await,
        RunState::Terminated(RunTerminal::Completed)
    );
    assert_eq!(tools.effect_count(), 1);
}

// covers: AK-F-003, UC-AK-01
#[tokio::test]
async fn plain_text_single_round_completes() {
    let store = Arc::new(MemoryRunStore::new());
    let model = Arc::new(MockModelPort::text("hello"));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let kernel = build_kernel(model.clone(), tools.clone(), policy, store.clone());

    let handle = kernel
        .start(start_request("turn-plain", "op-plain", "hi"))
        .await
        .unwrap();
    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));

    let all = facts(&*store, "turn-plain").await;
    let kinds = fact_kinds(&all);
    assert_eq!(
        kinds,
        vec![
            FactKind::RunAdmitted,
            FactKind::ModelResponseCommitted,
            FactKind::RunTerminal
        ]
    );
    assert_eq!(model.send_count(), 1);
    assert_eq!(tools.entry_count(), 0);
    assert_eq!(tools.effect_count(), 0);
    // 唯一终态。
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::RunTerminal)
            .count(),
        1
    );
}

/// 过滤出关键事实类别序列（忽略 CallPrepared/GrantConsumed 等过程事实）。
fn key_sequence(facts: &[FactEnvelope]) -> Vec<FactKind> {
    facts
        .iter()
        .map(|f| f.fact.kind())
        .filter(|kind| {
            matches!(
                kind,
                FactKind::ModelResponseCommitted
                    | FactKind::ExecutionPermitted
                    | FactKind::ToolOutcomeCommitted
                    | FactKind::RunTerminal
            )
        })
        .collect()
}

fn call_of(fact: &FactEnvelope) -> Option<CallId> {
    match &fact.fact {
        DurableFact::ExecutionPermitted { permit } => Some(permit.call_id.clone()),
        DurableFact::ToolOutcomeCommitted { call_id, .. } => Some(call_id.clone()),
        _ => None,
    }
}

// covers: AK-F-003, UC-AK-01
#[tokio::test]
async fn two_rounds_concurrent_tools_barrier_then_completed() {
    let store = Arc::new(MemoryRunStore::new());
    let step1 = ModelStep::text("working").with_tools(vec![
        intent("call-a", "tool-a", serde_json::json!({"x": 1})),
        intent("call-b", "tool-b", serde_json::json!({"x": 2})),
    ]);
    let step2 = ModelStep::text("done");
    let model = Arc::new(MockModelPort::new(vec![step1, step2]));
    let tools = Arc::new(MockToolPort::new(
        vec![
            tool_def("tool-a", ToolExecutionMode::Concurrent),
            tool_def("tool-b", ToolExecutionMode::Concurrent),
        ],
        binding().tool_catalog_digest,
    ));
    // 并发汇合闸：若内核串行执行将死锁，超时即证明并发性。
    tools.set_rendezvous(Rendezvous::new(2));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let kernel = build_kernel(model.clone(), tools.clone(), policy, store.clone());

    let handle = kernel
        .start(start_request("turn-tools", "op-tools", "do work"))
        .await
        .unwrap();
    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));

    let all = facts(&*store, "turn-tools").await;
    // 关键事实序列：回复先于副作用，每槽 EP 先于 TOC，结果先于收尾回复，唯一终态。
    assert_eq!(
        key_sequence(&all),
        vec![
            FactKind::ModelResponseCommitted,
            FactKind::ExecutionPermitted,
            FactKind::ExecutionPermitted,
            FactKind::ToolOutcomeCommitted,
            FactKind::ToolOutcomeCommitted,
            FactKind::ModelResponseCommitted,
            FactKind::RunTerminal,
        ]
    );
    for call in ["call-a", "call-b"] {
        let ep = all
            .iter()
            .find(|f| {
                f.fact.kind() == FactKind::ExecutionPermitted
                    && call_of(f) == Some(CallId::new(call))
            })
            .unwrap();
        let toc = all
            .iter()
            .find(|f| {
                f.fact.kind() == FactKind::ToolOutcomeCommitted
                    && call_of(f) == Some(CallId::new(call))
            })
            .unwrap();
        assert!(
            ep.commit_seq < toc.commit_seq,
            "gate must precede outcome for {call}"
        );
    }
    assert_eq!(model.send_count(), 2);
    assert_eq!(tools.entry_count(), 2);
    assert_eq!(tools.effect_count(), 2);
    assert_eq!(
        tools
            .duplicate_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        tools.unauthorized.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::RunTerminal)
            .count(),
        1
    );
}

// covers: UC-AK-02, AK-F-008
#[tokio::test]
async fn approval_waiting_external_resume_allow_then_completed() {
    let store = Arc::new(MemoryRunStore::new());
    let step1 = ModelStep::text("need approval").with_tools(vec![intent(
        "call-a",
        "tool-a",
        serde_json::json!({"x": 1}),
    )]);
    let step2 = ModelStep::text("approved and done");
    let model = Arc::new(MockModelPort::new(vec![step1, step2]));
    let tools = Arc::new(MockToolPort::new(
        vec![tool_def("tool-a", ToolExecutionMode::Exclusive)],
        binding().tool_catalog_digest,
    ));
    let policy = Arc::new(MockPolicyService::new(
        store.clone(),
        PolicyScript::NeedApproval,
    ));
    let kernel = build_kernel(model.clone(), tools.clone(), policy.clone(), store.clone());

    let handle = kernel
        .start(start_request("turn-approval", "op-approval", "sensitive"))
        .await
        .unwrap();
    // 到达 WaitingExternal 并停泊。
    let state = wait_state(&kernel, &handle.run_id, |s| s == RunState::WaitingExternal).await;
    assert_eq!(state, RunState::WaitingExternal);
    let parked = facts(&*store, "turn-approval").await;
    assert!(
        parked
            .iter()
            .any(|f| f.fact.kind() == FactKind::ApprovalPending)
    );
    assert!(
        parked
            .iter()
            .any(|f| f.fact.kind() == FactKind::WaitingExternal)
    );
    assert!(
        !parked
            .iter()
            .any(|f| f.fact.kind() == FactKind::ExecutionPermitted)
    );
    assert_eq!(tools.effect_count(), 0);
    let revision_before = kernel
        .snapshot(handle.run_id.clone())
        .await
        .unwrap()
        .revision;

    // 外部审批答复后恢复（接管换发新 fence）。
    policy.deliver_approval("approval-call-a", mocks::ApprovalAnswer::Approve);
    let resumed = kernel
        .resume(ResumeRunRequest {
            schema_version: 1,
            operation_id: OperationId::new("op-resume-approval"),
            run_id: handle.run_id.clone(),
            expected_revision: revision_before,
        })
        .await
        .unwrap();
    assert_eq!(resumed.run_id, handle.run_id);

    let state = wait_terminal(&kernel, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));

    let all = facts(&*store, "turn-approval").await;
    assert_eq!(model.send_count(), 2);
    assert_eq!(tools.entry_count(), 1);
    assert_eq!(tools.effect_count(), 1);
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::ExecutionPermitted)
            .count(),
        1
    );
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::ApprovalPending)
            .count(),
        1
    );
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::RunTerminal)
            .count(),
        1
    );
    // 屏障通过后才有一次审批后的模型收尾：第二个回复在结果之后。
    let toc = all
        .iter()
        .find(|f| f.fact.kind() == FactKind::ToolOutcomeCommitted)
        .unwrap();
    let replies: Vec<&FactEnvelope> = all
        .iter()
        .filter(|f| f.fact.kind() == FactKind::ModelResponseCommitted)
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(toc.commit_seq < replies[1].commit_seq);

    // 旧 fence（接纳时为 1）写入被拒绝。
    let stale = store
        .commit(support::commit_request(
            "turn-approval",
            handle.run_id.as_str(),
            "op-stale-probe",
            1,
            kernel
                .snapshot(handle.run_id.clone())
                .await
                .unwrap()
                .revision,
            vec![support::new_fact(
                "stale-probe",
                DurableFact::CancelRequested {
                    operation_id: OperationId::new("op-stale-probe"),
                    reason: "probe".to_string(),
                },
            )],
        ))
        .await;
    assert_eq!(
        stale.unwrap_err().code,
        core_contracts::agent_kernel::KernelErrorCode::StaleRun
    );
    let _ = FencingToken(1);
}
