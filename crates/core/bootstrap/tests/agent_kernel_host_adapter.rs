//! PR-7 宿主适配集成测试：prompt／abort／status／resume／steer 经真实内核装配映射。
//!
//! kernel 经真实四端口适配＋脚本模型驱动；公开 HTTP 入口不参与（v2 仍权威）。

#[path = "support/kernel_assembly.rs"]
mod kernel_assembly;

use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{RunHandle, RunState, RunTerminal, SteerIntent};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, VisibilityStatus,
};
use codeagent_plugin_agent_kernel::digest;
use codeagent_plugin_authorization_and_approval::{
    gateway::RiskLevel,
    kernel_policy::{ApprovalState, KernelPolicyAdapter, KernelPolicyAssembly},
};
use core_bootstrap::host_adapter::{
    HostAdapterError, HostPromptDisposition, KernelHostAdapter, operation_id_for, turn_id_for,
};
use core_contracts::agent_kernel::{DurableFact, FactKind, RunId};
use core_contracts::{SessionId, TurnId};
use kernel_assembly::{KernelAssembly, binding_facts, text_round, tool_round};

fn request(session: &str, text: &str) -> RunAgentRequest {
    let mut options = AgentOptions::new(session.into(), "assistant");
    // 脚本 ModelPort 的固定路由：绑定必须冻结同一路由（真实适配器核对 resolved）。
    options.presenter.model = Some(
        agent_runtime_contracts::execution_and_scheduling::ModelRef::new("script", "script-model"),
    );
    RunAgentRequest::new(SessionId::new(session), Prompt::text(text), options)
}

async fn wait_terminal(adapter: &KernelHostAdapter, run_id: &RunId) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = adapter.snapshot(run_id.clone()).await.expect("snapshot");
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

async fn wait_state(adapter: &KernelHostAdapter, run_id: &RunId, target: RunState) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = adapter.snapshot(run_id.clone()).await.expect("snapshot");
        if snapshot.state == target {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not reach {target:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn facts(
    assembly: &KernelAssembly,
    turn: &TurnId,
) -> Vec<core_contracts::agent_kernel::FactEnvelope> {
    use agent_runtime_contracts::agent_kernel::{HistoryQuery, RunStore};
    assembly
        .store
        .history(HistoryQuery {
            turn_id: turn.clone(),
            run_id: None,
            after_commit_seq: None,
            limit: 1_000,
        })
        .await
        .expect("history")
        .facts
}

#[tokio::test]
async fn prompt_maps_to_kernel_start_and_registers_identity() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-prompt");

    let receipt = adapter
        .prompt(request("session-prompt", "hello"), Some("message-1"))
        .await
        .expect("prompt maps");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("first prompt must start a new turn");
    };
    // 身份映射：turn/op 由 (session, prompt_key) 确定性派生，run 由内核派生并登记。
    assert_eq!(receipt.prompt_key, "message-1");
    assert_eq!(
        receipt.turn_id,
        turn_id_for(&session, "message-1").expect("turn")
    );
    assert_eq!(handle.turn_id, receipt.turn_id);
    assert_eq!(
        receipt.operation_id,
        operation_id_for(&session, "message-1").expect("op")
    );
    assert_eq!(
        adapter
            .identity()
            .run_for_prompt(&session, "message-1")
            .expect("lookup"),
        Some(handle.run_id.clone())
    );
    assert!(
        receipt
            .links
            .iter()
            .any(|link| link.legacy_kind == "v2_session")
    );
    assert!(
        receipt
            .links
            .iter()
            .any(|link| link.legacy_kind == "v2_prompt")
    );

    // 绑定冻结：快照绑定与构造器输出一致，摘要可复核。
    let snapshot = adapter
        .snapshot(handle.run_id.clone())
        .await
        .expect("snapshot");
    let expected = adapter
        .bindings()
        .build(&request("session-prompt", "hello"))
        .expect("binding");
    assert_eq!(snapshot.binding, expected);
    assert_eq!(
        receipt.binding_digest,
        digest::run_binding_digest(&expected).expect("digest")
    );

    let state = wait_terminal(&adapter, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        adapter
            .committed_reply(&receipt.turn_id, &handle.run_id)
            .await
            .expect("reply projection"),
        Some("echo: hello".to_owned())
    );
    let all = facts(&assembly, &receipt.turn_id).await;
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::RunTerminal)
            .count(),
        1
    );
    assembly.retire().await;
}

#[tokio::test]
async fn prompt_is_idempotent_for_same_logical_input() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));

    let first = adapter
        .prompt(request("session-idem", "hello"), Some("message-1"))
        .await
        .expect("first prompt");
    let HostPromptDisposition::Started(first_handle) = &first.disposition else {
        panic!("first prompt starts");
    };
    let second = adapter
        .prompt(request("session-idem", "hello"), Some("message-1"))
        .await
        .expect("retry prompt");
    let HostPromptDisposition::Started(second_handle) = &second.disposition else {
        panic!("retry starts");
    };
    assert_eq!(
        first_handle.run_id, second_handle.run_id,
        "same logical input reuses the run"
    );
    let state = wait_terminal(&adapter, &first_handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 同键异文：登记层冲突，不静默合并。
    let conflict = adapter
        .prompt(request("session-idem", "different"), Some("message-1"))
        .await;
    assert!(matches!(
        conflict,
        Err(HostAdapterError::IdentityConflict(_))
    ));
    assembly.retire().await;
}

/// 等待门控模型流开始（驱动活体停留在模型步骤）。
async fn wait_stream_started(assembly: &KernelAssembly) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while assembly.sends.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "model stream did not start"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn abort_maps_to_cancel_and_never_crosses_the_gate() {
    // 门控模型：驱动活体停留在模型流中，取消经真实适配器收敛。
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-abort");

    // 未登记会话：未受理而不是报错。
    let unknown = adapter.abort(&session).await.expect("abort unknown");
    assert!(!unknown.accepted);
    assert_eq!(unknown.run_id, None);

    let receipt = adapter
        .prompt(request("session-abort", "hello"), Some("m-abort"))
        .await
        .expect("prompt");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("starts");
    };
    wait_stream_started(&assembly).await;

    let aborted = adapter.abort(&session).await.expect("abort maps");
    assert!(aborted.accepted);
    assert_eq!(aborted.run_id, Some(handle.run_id.clone()));
    let state = wait_terminal(&adapter, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Cancelled));
    // 完整回复未提交、无工具跨门：取消发生在提交门之前。
    let all = facts(&assembly, &receipt.turn_id).await;
    assert!(
        !all.iter()
            .any(|f| f.fact.kind() == FactKind::ModelResponseCommitted)
    );
    assert!(
        !all.iter()
            .any(|f| f.fact.kind() == FactKind::ExecutionPermitted)
    );
    assert!(
        all.iter()
            .any(|f| f.fact.kind() == FactKind::CancelRequested)
    );
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }

    // 终态后再 abort：未受理。
    let again = adapter.abort(&session).await.expect("abort terminal");
    assert!(!again.accepted);
    assembly.retire().await;
}

#[tokio::test]
async fn abort_parked_run_persists_cancel_without_fabricating_terminal() {
    let tools = [(
        "tool-a",
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round(
                "need approval",
                &[("call-a", "tool-a", serde_json::json!({"x":1}))],
            ),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-parked-abort");

    let receipt = adapter
        .prompt(request("session-parked-abort", "hello"), Some("m-parked"))
        .await
        .expect("prompt");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("starts");
    };
    wait_state(&adapter, &handle.run_id, RunState::WaitingExternal).await;

    // 等待人工审批的 Run 的 abort：受理并持久化 CancelRequested；受理不等于执行已停止，
    // 终态由显式恢复决策收束，适配层不伪造 Cancelled。
    let aborted = adapter.abort(&session).await.expect("abort parked");
    assert!(aborted.accepted);
    let all = facts(&assembly, &receipt.turn_id).await;
    assert!(
        all.iter()
            .any(|f| f.fact.kind() == FactKind::CancelRequested)
    );
    let snapshot = adapter
        .snapshot(handle.run_id.clone())
        .await
        .expect("snapshot");
    assert_eq!(snapshot.state, RunState::WaitingExternal);
    assert_eq!(
        assembly.counters[0].load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assembly.retire().await;
}

#[tokio::test]
async fn status_maps_busy_waiting_and_idle_without_leaking_internal_states() {
    // 阶段一：活体 Run → busy；取消终态 → idle。
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-status");

    let idle = adapter.status(&session).await.expect("status idle");
    assert_eq!(idle.status, VisibilityStatus::Idle);
    assert_eq!(idle.run_id, None);

    let receipt = adapter
        .prompt(request("session-status", "hello"), Some("m-status"))
        .await
        .expect("prompt");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("starts");
    };
    wait_stream_started(&assembly).await;
    let busy = adapter.status(&session).await.expect("status busy");
    assert_eq!(busy.status, VisibilityStatus::Busy);
    assert_eq!(busy.run_id, Some(handle.run_id.clone()));
    assert!(busy.revision.is_some());

    adapter.abort(&session).await.expect("abort");
    wait_terminal(&adapter, &handle.run_id).await;
    let settled = adapter.status(&session).await.expect("status settled");
    assert_eq!(settled.status, VisibilityStatus::Idle);
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    assembly.retire().await;

    // 阶段二：审批等待 → requires_action；答复并接管完成 → idle。
    let tools = [(
        "tool-a",
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round(
                "need approval",
                &[("call-a", "tool-a", serde_json::json!({"x":1}))],
            ),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-status-waiting");
    let receipt = adapter
        .prompt(request("session-status-waiting", "hello"), Some("m-status"))
        .await
        .expect("prompt");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("starts");
    };
    wait_state(&adapter, &handle.run_id, RunState::WaitingExternal).await;
    let waiting = adapter.status(&session).await.expect("status waiting");
    assert_eq!(waiting.status, VisibilityStatus::RequiresAction);
    assert_eq!(waiting.run_id, Some(handle.run_id.clone()));

    let parked = facts(&assembly, &receipt.turn_id).await;
    let approval_id = parked
        .iter()
        .find_map(|fact| match &fact.fact {
            DurableFact::ApprovalPending { approval } => Some(approval.approval_id.clone()),
            _ => None,
        })
        .expect("approval pending fact");
    let mut tools_map = std::collections::BTreeMap::new();
    tools_map.insert(
        kernel_assembly::fixtures::capability_key("tool-a"),
        kernel_assembly::fixtures::capability(RiskLevel::High),
    );
    let answer = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: assembly.gateway.clone(),
        ledger: assembly.ledger.clone(),
        writer: assembly.store.clone(),
        tools: tools_map,

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    });
    answer
        .record_decision(&approval_id, ApprovalState::Approved, "idem-approve")
        .await
        .expect("approve");
    adapter.resume(&session).await.expect("resume");
    wait_terminal(&adapter, &handle.run_id).await;
    let settled = adapter.status(&session).await.expect("status settled");
    assert_eq!(settled.status, VisibilityStatus::Idle);
    assembly.retire().await;
}

#[tokio::test]
async fn resume_maps_takeover_after_approval_and_is_idempotent_when_terminal() {
    let tools = [(
        "tool-a",
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round(
                "need approval",
                &[("call-a", "tool-a", serde_json::json!({"x":1}))],
            ),
            text_round("approved and done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-resume");

    // 未登记会话：resume 按输入错误拒绝。
    assert!(matches!(
        adapter.resume(&session).await,
        Err(HostAdapterError::InvalidInput(_))
    ));

    let receipt = adapter
        .prompt(request("session-resume", "hello"), Some("m-resume"))
        .await
        .expect("prompt");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("starts");
    };
    wait_state(&adapter, &handle.run_id, RunState::WaitingExternal).await;

    // 经真实 Policy 适配器答复审批；镜像写入推进 Turn 修订。
    let mut other_facts = binding_facts(assembly.catalog_digest.clone());
    other_facts.subject.subject_id = "another-subject".into();
    let other_adapter = assembly.facade(other_facts);
    let before = adapter.snapshot(handle.run_id.clone()).await.unwrap();
    assert!(matches!(
        other_adapter.resume_run(handle.run_id.clone()).await,
        Err(HostAdapterError::Kernel(error))
            if error.code == core_contracts::agent_kernel::KernelErrorCode::SubjectChanged
    ));
    let after = adapter.snapshot(handle.run_id.clone()).await.unwrap();
    assert_eq!(before, after, "rejected takeover must not mutate the run");
    let parked = facts(&assembly, &receipt.turn_id).await;
    let approval_id = parked
        .iter()
        .find_map(|f| match &f.fact {
            DurableFact::ApprovalPending { approval } => Some(approval.approval_id.clone()),
            _ => None,
        })
        .expect("approval pending fact");
    let mut tools_map = std::collections::BTreeMap::new();
    tools_map.insert(
        kernel_assembly::fixtures::capability_key("tool-a"),
        kernel_assembly::fixtures::capability(RiskLevel::High),
    );
    let answer = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: assembly.gateway.clone(),
        ledger: assembly.ledger.clone(),
        writer: assembly.store.clone(),
        tools: tools_map,

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    });
    answer
        .record_decision(&approval_id, ApprovalState::Approved, "idem-approve")
        .await
        .expect("approve");

    // facade.resume 以当前快照修订接管，不需要调用方手工读修订。
    let resumed: RunHandle = adapter.resume(&session).await.expect("resume maps");
    assert_eq!(resumed.run_id, handle.run_id, "resume keeps run_id");
    let state = wait_terminal(&adapter, &handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));
    assert_eq!(
        assembly.counters[0].load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 2);
    let all = facts(&assembly, &receipt.turn_id).await;
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::ExecutionPermitted)
            .count(),
        1
    );

    // 终态后 resume：幂等返回原句柄。
    let again = adapter.resume(&session).await.expect("terminal resume");
    assert_eq!(again.run_id, handle.run_id);
    assert!(matches!(
        other_adapter.resume_run(handle.run_id.clone()).await,
        Err(HostAdapterError::Kernel(error))
            if error.code == core_contracts::agent_kernel::KernelErrorCode::SubjectChanged
    ));
    assembly.retire().await;
}

#[tokio::test]
async fn new_prompt_after_terminal_starts_a_new_turn() {
    let assembly = KernelAssembly::text_only(vec![text_round("first"), text_round("second")]).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-new-turn");

    let first = adapter
        .prompt(request("session-new-turn", "hello"), Some("m-first"))
        .await
        .expect("first prompt");
    let HostPromptDisposition::Started(first_handle) = &first.disposition else {
        panic!("starts");
    };
    wait_terminal(&adapter, &first_handle.run_id).await;

    // 当前 Run 已终态：新逻辑输入接纳为新 Turn（一次输入一个 Turn 的最小映射）。
    let second = adapter
        .prompt(request("session-new-turn", "next task"), Some("m-second"))
        .await
        .expect("second prompt");
    let HostPromptDisposition::Started(second_handle) = &second.disposition else {
        panic!("idle session must start a new turn");
    };
    assert_ne!(second.turn_id, first.turn_id);
    assert_ne!(second_handle.run_id, first_handle.run_id);
    assert_eq!(
        adapter
            .identity()
            .turns_for_session(&session)
            .expect("turns"),
        vec![first.turn_id.clone(), second.turn_id.clone()]
    );
    let state = wait_terminal(&adapter, &second_handle.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 2);
    assembly.retire().await;
}

#[tokio::test]
async fn explicit_steer_maps_successor_on_terminal_run() {
    let assembly = KernelAssembly::text_only(vec![text_round("first"), text_round("second")]).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-steer");

    let first = adapter
        .prompt(request("session-steer", "hello"), Some("m-first"))
        .await
        .expect("first prompt");
    let HostPromptDisposition::Started(first_handle) = &first.disposition else {
        panic!("starts");
    };
    wait_terminal(&adapter, &first_handle.run_id).await;

    // 显式转向：当前 Run 已终态，Interject 立即接纳后继 Run，复用同一 Turn。
    let accepted = adapter
        .steer(
            &session,
            "follow up".to_owned(),
            "m-second",
            SteerIntent::Interject,
        )
        .await
        .expect("steer maps");
    assert_eq!(accepted.turn_id, first.turn_id);
    let successor = accepted.resulting_run.as_ref().expect("successor run");
    assert_eq!(successor.turn_id, first.turn_id);
    assert_ne!(successor.run_id, first_handle.run_id);
    assert_eq!(
        adapter
            .identity()
            .run_for_prompt(&session, "m-second")
            .expect("lookup"),
        Some(successor.run_id.clone())
    );
    let state = wait_terminal(&adapter, &successor.run_id).await;
    assert_eq!(state, RunState::Terminated(RunTerminal::Completed));
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 2);

    // 没有登记 Run 的会话：转向按输入错误拒绝。
    assert!(matches!(
        adapter
            .steer(
                &SessionId::new("session-unknown"),
                "x".to_owned(),
                "k",
                SteerIntent::Interject
            )
            .await,
        Err(HostAdapterError::InvalidInput(_))
    ));
    assembly.retire().await;
}

#[tokio::test]
async fn steer_after_turn_queues_while_current_run_is_not_terminal() {
    let tools = [(
        "tool-a",
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round(
                "need approval",
                &[("call-a", "tool-a", serde_json::json!({"x":1}))],
            ),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-queue");

    let receipt = adapter
        .prompt(request("session-queue", "hello"), Some("m-queue"))
        .await
        .expect("prompt");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("starts");
    };
    wait_state(&adapter, &handle.run_id, RunState::WaitingExternal).await;

    // steer=Some(false)：排队语义（AfterTurn），命令受理但尚未形成新 Run。
    let mut queued = request("session-queue", "queued input");
    queued.steer = Some(false);
    let steered = adapter
        .prompt(queued, Some("m-queued"))
        .await
        .expect("queued steer");
    let HostPromptDisposition::Steered(accepted) = &steered.disposition else {
        panic!("non-terminal current run must steer");
    };
    assert_eq!(accepted.turn_id, receipt.turn_id);
    assert!(
        accepted.resulting_run.is_none(),
        "AfterTurn on a live run only queues"
    );

    // 收束当前 Run：答复审批为 Denied 后显式接管，Run 收敛到唯一终态。
    let parked = facts(&assembly, &receipt.turn_id).await;
    let approval_id = parked
        .iter()
        .find_map(|fact| match &fact.fact {
            DurableFact::ApprovalPending { approval } => Some(approval.approval_id.clone()),
            _ => None,
        })
        .expect("approval pending fact");
    let mut tools_map = std::collections::BTreeMap::new();
    tools_map.insert(
        kernel_assembly::fixtures::capability_key("tool-a"),
        kernel_assembly::fixtures::capability(RiskLevel::High),
    );
    let answer = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: assembly.gateway.clone(),
        ledger: assembly.ledger.clone(),
        writer: assembly.store.clone(),
        tools: tools_map,

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    });
    answer
        .record_decision(&approval_id, ApprovalState::Denied, "idem-deny")
        .await
        .expect("deny");
    adapter.resume(&session).await.expect("resume");
    wait_terminal(&adapter, &handle.run_id).await;
    assembly.retire().await;
}

/// 续推上限不应占用工具循环的额度。
///
/// v2 里「续推」与「工具循环」是两个独立计数：续推指本轮结束后扩展要求再来一轮，
/// 工具调用后的下一轮模型调用不算续推。因此一个从未续推、只是连续调用工具的 Run，
/// 在「最多续推 0 次」下仍应正常完成。本用例全程不启用续推。
#[tokio::test]
async fn tool_loop_does_not_consume_the_continuation_allowance() {
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round("step 1", &[("call-1", "Counter", serde_json::json!({}))]),
            tool_round("step 2", &[("call-2", "Counter", serde_json::json!({}))]),
            text_round("done"),
        ],
        &[(
            "Counter",
            tool_execution_contracts::ToolExecutionMode::Exclusive,
        )],
        RiskLevel::Low,
    )
    .await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let session = SessionId::new("session-continuation");

    let mut req = request("session-continuation", "do two steps");
    req.limits.max_continuations = Some(0);
    let receipt = adapter
        .prompt(req, Some("message-continuation"))
        .await
        .expect("prompt maps");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("prompt must start a new turn");
    };

    let state = wait_terminal(&adapter, &handle.run_id).await;
    eprintln!(
        "[continuation-allowance] state={state:?} sends={} turns={}",
        assembly.sends.load(std::sync::atomic::Ordering::SeqCst),
        handle.turn_id.as_str()
    );
    assembly.retire().await;

    assert_eq!(
        state,
        RunState::Terminated(RunTerminal::Completed),
        "a Run that never continues must not be cut short by the continuation cap"
    );
}

/// 子代理经 run_agent 派发时，把轮数上限写进 limits.max_turns。内核适配层须按原值生效，
/// 且不受续推上限影响（子代理请求通常不声明续推上限，此前提下不得被压低）。
#[test]
fn subagent_max_turns_is_honored_by_the_kernel_adapter() {
    use core_bootstrap::host_adapter::BindingBuilder;
    use core_contracts::agent_kernel::{Digest, DigestAlgorithm};
    let catalog =
        Digest::new(DigestAlgorithm::Sha256, digest::sha256_hex(b"catalog")).expect("digest");
    let builder = BindingBuilder::new(binding_facts(catalog)).expect("builder");
    // 子代理定义 maxTurns=3、不声明续推上限：内核轮数上限应为 3。
    let mut req = request("s-subagent", "do the task");
    req.limits.max_turns = Some(3);
    req.limits.max_continuations = None;
    assert_eq!(
        builder.build(&req).expect("build").limits.max_turns,
        Some(3)
    );
    // 即便同时声明续推上限为 0，轮数上限仍按原值 3 生效。
    req.limits.max_continuations = Some(0);
    assert_eq!(
        builder.build(&req).expect("build").limits.max_turns,
        Some(3)
    );
}

/// item7：轮数上限只由显式 max_turns 决定；续推上限不再折算成轮数上限。
///
/// 续推与工具循环是两个独立计数，折算会让连续调用工具的 Run 被提前终止。
#[test]
fn map_limits_does_not_fold_max_continuations_into_turn_cap() {
    use core_bootstrap::host_adapter::BindingBuilder;
    use core_contracts::agent_kernel::{Digest, DigestAlgorithm};
    let catalog =
        Digest::new(DigestAlgorithm::Sha256, digest::sha256_hex(b"catalog")).expect("digest");
    let builder = BindingBuilder::new(binding_facts(catalog)).expect("builder");
    let mut req = request("s-cont", "hello");
    // 续推上限为 0 不得把轮数上限压到 1：工具循环仍然可以进行。
    req.limits.max_continuations = Some(0);
    assert_eq!(
        builder.build(&req).expect("build").limits.max_turns,
        Some(8)
    );
    // 显式轮数上限按原值生效，不受续推上限影响。
    req.limits.max_continuations = Some(2);
    req.limits.max_turns = Some(5);
    assert_eq!(
        builder.build(&req).expect("build").limits.max_turns,
        Some(5)
    );
    // 两者都未声明时沿用宿主缺省轮数上限。
    req.limits.max_continuations = None;
    req.limits.max_turns = None;
    assert_eq!(
        builder.build(&req).expect("build").limits.max_turns,
        Some(8)
    );
}
