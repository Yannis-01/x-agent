//! PR-9 kernel 背书 AgentRuntimeService 兼容 facade 集成测试（sdv_）。
//!
//! facade 经 PR-7 宿主适配映射到真实内核装配（四端口＋脚本模型）：
//! run_agent→start、wait_submission→终态投影、status/list→注册表投影、
//! abort→cancel、dispose→close、shutdown→门禁收束。安全不变量：幂等不双执行、
//! 停泊取消经内核收束（含停泊取消修复）、Unknown 不改 Cancelled。
//! 公开载荷一致性与消费方同槽验证见 sdv_runtime_facade_consumer.rs；
//! opt-in 默认 v2 的端到端验证见 sdv_runtime_facade_optin.rs。

#[path = "support/kernel_cutover.rs"]
mod cutover_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{RunState, RunTerminal};
use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AgentError, LoopOutcome, RunDisposition, RuntimeLifecycle, ShutdownMode,
    SubmissionOutcome, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
use codeagent_plugin_authorization_and_approval::{
    gateway::RiskLevel,
    kernel_policy::{ApprovalState, KernelPolicyAdapter, KernelPolicyAssembly},
};
use core_bootstrap::runtime_facade::KernelAgentRuntimeFacade;
use core_contracts::agent_kernel::{DurableFact, FactKind, ToolOutcome};
use core_contracts::{SessionId, TurnId};
use cutover_support::kernel_assembly::{KernelAssembly, binding_facts, text_round, tool_round};
use cutover_support::{cancelling_tool, request};
use serde_json::json;
use tokio::sync::Notify;
use tool_execution_contracts::ToolExecutionMode as RuntimeMode;

fn build_facade(assembly: &KernelAssembly) -> KernelAgentRuntimeFacade {
    KernelAgentRuntimeFacade::new(Arc::new(
        assembly.facade(binding_facts(assembly.catalog_digest.clone())),
    ))
}

async fn wait_visibility(
    facade: &KernelAgentRuntimeFacade,
    session: &SessionId,
    target: VisibilityStatus,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(snapshot) = facade.status(session)
            && snapshot.agent_state.status == target
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "visibility did not reach {target:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_state(
    facade: &KernelAgentRuntimeFacade,
    run_id: &core_contracts::agent_kernel::RunId,
    target: RunState,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = facade
            .host_adapter()
            .snapshot(run_id.clone())
            .await
            .expect("snapshot");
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

async fn wait_stream_started(assembly: &KernelAssembly) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while assembly.sends.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "model stream did not start"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn turn_facts(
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

/// 经真实 Policy 适配器答复审批（与 PR-7 测试同一路径）。
async fn answer_approval(assembly: &KernelAssembly, turn: &TurnId, decision: ApprovalState) {
    let facts = turn_facts(assembly, turn).await;
    let approval_id = facts
        .iter()
        .find_map(|fact| match &fact.fact {
            DurableFact::ApprovalPending { approval } => Some(approval.approval_id.clone()),
            _ => None,
        })
        .expect("approval pending fact");
    let mut tools = std::collections::BTreeMap::new();
    tools.insert(
        cutover_support::kernel_assembly::fixtures::capability_key("tool-a"),
        cutover_support::kernel_assembly::fixtures::capability(RiskLevel::High),
    );
    let answer = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: assembly.gateway.clone(),
        ledger: assembly.ledger.clone(),
        writer: assembly.store.clone(),
        tools,

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    });
    answer
        .record_decision(&approval_id, decision, "idem-facade")
        .await
        .expect("record decision");
}

fn started_run(
    receipt: &agent_runtime_contracts::execution_and_scheduling::RunAgentReceipt,
) -> String {
    let RunDisposition::Started { run_id } = &receipt.disposition else {
        panic!(
            "expected Started disposition, got {:?}",
            receipt.disposition
        );
    };
    run_id.as_str().to_owned()
}

#[tokio::test]
async fn sdv_run_agent_maps_to_kernel_start_and_identity() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-start");
    assert_eq!(facade.lifecycle(), RuntimeLifecycle::Open);

    let receipt = facade
        .run_agent(request("session-start", "hello"))
        .await
        .expect("run_agent");
    let run_id = started_run(&receipt);
    assert!(
        run_id.starts_with("run-"),
        "kernel run id must surface unchanged: {run_id}"
    );
    assert!(
        receipt
            .submission_id
            .as_str()
            .starts_with("kernel-runtime-")
    );
    assert!(receipt.instance_id.as_str().contains("-i1"));

    // 身份映射复用 PR-7 IdentityMap：session↔turn、prompt↔run。
    let turns = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns");
    assert_eq!(turns.len(), 1);
    let (_, current) = facade
        .identity()
        .current(&session)
        .expect("current")
        .expect("registered");
    assert_eq!(current.as_str(), run_id);
    let links = facade
        .identity()
        .links_for_session(&session)
        .expect("links");
    assert!(links.iter().any(|link| link.legacy_kind == "v2_session"));
    assert!(links.iter().any(|link| link.legacy_kind == "v2_prompt"));

    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected Executed, got {:?}", report.outcome);
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    assert_eq!(run.reply.as_deref(), Some("echo: hello"));
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 1);
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_run_agent_idempotent_replay_no_double_execution() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-idem");

    let first = facade
        .run_agent(request("session-idem", "hello"))
        .await
        .expect("first");
    let second = facade
        .run_agent(request("session-idem", "hello"))
        .await
        .expect("retry");
    assert_eq!(
        first.submission_id, second.submission_id,
        "same logical input replays the submission"
    );
    assert_eq!(
        started_run(&first),
        started_run(&second),
        "same logical input reuses the run"
    );
    let report = facade
        .wait_submission(&session, &first.submission_id)
        .await
        .expect("wait");
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        1,
        "no double model send"
    );

    // 不同逻辑输入：新提交、新 Turn。
    let third = facade
        .run_agent(request("session-idem", "another task"))
        .await
        .expect("third");
    assert_ne!(third.submission_id, first.submission_id);
    assert_ne!(started_run(&third), started_run(&first));
    assert_eq!(
        facade
            .identity()
            .turns_for_session(&session)
            .expect("turns")
            .len(),
        2
    );
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_wait_submission_projects_terminal_report_and_replays() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: report")]).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-report");
    let receipt = facade
        .run_agent(request("session-report", "hello"))
        .await
        .expect("run");
    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assert_eq!(report.submission_id, receipt.submission_id);
    assert_eq!(
        report.run_id.as_ref().map(|id| id.as_str().to_owned()),
        Some(started_run(&receipt))
    );
    assert!(!report.abort_requested);
    assert!(report.errors.is_empty());
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected Executed");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    assert_eq!(run.reply.as_deref(), Some("echo: report"));
    assert_eq!(run.turn_count, 1);
    assert_eq!(run.usage.model_requests, 1);
    assert_eq!(run.usage.prompt_tokens, 7);
    assert_eq!(run.usage.completion_tokens, 3);
    assert_eq!(run.usage.tool_calls, 0);
    assert!(run.safe_exit);
    assert!(run.stop_reason.is_none());
    // 幂等重 wait：同一报告。
    let again = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("re-wait");
    assert_eq!(again, report);
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_status_and_list_project_registry_without_internal_states() {
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-status");
    // 未登记会话：NotFound（与 v2 实例目录一致）。
    assert_eq!(facade.status(&session).unwrap_err(), AgentError::NotFound);
    assert!(facade.list().expect("list").is_empty());

    let receipt = facade
        .run_agent(request("session-status", "hello"))
        .await
        .expect("run");
    wait_stream_started(&assembly).await;
    let busy = facade.status(&session).expect("status");
    assert_eq!(busy.agent_state.status, VisibilityStatus::Busy);
    assert_eq!(busy.identity.session_id, session);
    let listed = facade.list().expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_state.status, VisibilityStatus::Busy);

    facade.abort(&session).await.expect("abort");
    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));
    wait_visibility(&facade, &session, VisibilityStatus::Idle).await;
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    assembly.retire().await;

    // 审批等待 → requires_action（PR-7 投影复用）。
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round("need approval", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-waiting");
    let receipt = facade
        .run_agent(request("session-waiting", "hello"))
        .await
        .expect("run");
    let run = core_contracts::agent_kernel::RunId::new(started_run(&receipt));
    wait_state(&facade, &run, RunState::WaitingExternal).await;
    wait_visibility(&facade, &session, VisibilityStatus::RequiresAction).await;
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_abort_maps_to_cancel_and_settles_interrupted() {
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-abort");
    // 未登记会话：NotFound（v2 同口径）。
    assert_eq!(
        facade.abort(&session).await.unwrap_err(),
        AgentError::NotFound
    );

    let receipt = facade
        .run_agent(request("session-abort", "hello"))
        .await
        .expect("run");
    wait_stream_started(&assembly).await;
    let aborted = facade.abort(&session).await.expect("abort");
    assert_eq!(aborted.disposition, AbortDisposition::Accepted);
    assert_eq!(
        aborted.run_id.as_ref().map(|id| id.as_str().to_owned()),
        Some(started_run(&receipt))
    );
    // 重复 abort：AlreadyInterrupting（v2 同口径）。
    let again = facade.abort(&session).await.expect("abort again");
    assert_eq!(again.disposition, AbortDisposition::AlreadyInterrupting);

    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assert!(report.abort_requested);
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected Executed");
    };
    assert_eq!(run.outcome, LoopOutcome::Interrupted);
    assert!(
        run.reply.is_none(),
        "cancelled run must not claim a committed reply"
    );
    let run_id = core_contracts::agent_kernel::RunId::new(started_run(&receipt));
    let snapshot = facade
        .host_adapter()
        .snapshot(run_id.clone())
        .await
        .expect("snapshot");
    assert_eq!(snapshot.state, RunState::Terminated(RunTerminal::Cancelled));
    let turn = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns")[0]
        .clone();
    let facts = turn_facts(&assembly, &turn).await;
    assert!(
        !facts
            .iter()
            .any(|f| f.fact.kind() == FactKind::ModelResponseCommitted)
    );
    assert!(
        facts
            .iter()
            .any(|f| f.fact.kind() == FactKind::CancelRequested)
    );
    // 终态后再 abort：NotRunning。
    let settled = facade.abort(&session).await.expect("abort terminal");
    assert_eq!(settled.disposition, AbortDisposition::NotRunning);
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_abort_parked_run_converges_via_kernel_resume() {
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round("need approval", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-parked");
    let receipt = facade
        .run_agent(request("session-parked", "hello"))
        .await
        .expect("run");
    let run = core_contracts::agent_kernel::RunId::new(started_run(&receipt));
    wait_state(&facade, &run, RunState::WaitingExternal).await;

    let aborted = facade.abort(&session).await.expect("abort parked");
    assert_eq!(aborted.disposition, AbortDisposition::Accepted);
    let turn = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns")[0]
        .clone();
    let facts = turn_facts(&assembly, &turn).await;
    assert!(
        facts
            .iter()
            .any(|f| f.fact.kind() == FactKind::CancelRequested)
    );
    // 受理不等于执行已停止：停泊 Run 仍在等待外部审批。
    let snapshot = facade
        .host_adapter()
        .snapshot(run.clone())
        .await
        .expect("snapshot");
    assert_eq!(snapshot.state, RunState::WaitingExternal);

    // wait_submission 经内核 resume 收束（停泊取消修复）：门前取消零执行。
    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assert!(report.abort_requested);
    let SubmissionOutcome::Executed(run_report) = &report.outcome else {
        panic!("expected Executed");
    };
    assert_eq!(run_report.outcome, LoopOutcome::Interrupted);
    let snapshot = facade
        .host_adapter()
        .snapshot(run.clone())
        .await
        .expect("snapshot");
    assert_eq!(snapshot.state, RunState::Terminated(RunTerminal::Cancelled));
    assert_eq!(
        assembly.counters[0].load(Ordering::SeqCst),
        0,
        "parked call must not execute"
    );
    let facts = turn_facts(&assembly, &turn).await;
    assert!(
        !facts
            .iter()
            .any(|f| f.fact.kind() == FactKind::ExecutionPermitted)
    );
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_crossed_gate_unknown_never_rewritten_to_cancelled() {
    let entered = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let tool = cancelling_tool(
        "tool-u",
        entered.clone(),
        started.clone(),
        RuntimeMode::Exclusive,
    );
    let assembly = KernelAssembly::with_custom_tools(
        vec![tool_round("work", &[("call-u", "tool-u", json!({"x":1}))])],
        vec![("tool-u", tool, RuntimeMode::Exclusive)],
        RiskLevel::Low,
    )
    .await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-unknown");
    let receipt = facade
        .run_agent(request("session-unknown", "work"))
        .await
        .expect("run");
    started.notified().await;
    assert_eq!(entered.load(Ordering::SeqCst), 1);

    facade.abort(&session).await.expect("abort crossed gate");
    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    let SubmissionOutcome::Executed(run_report) = &report.outcome else {
        panic!("expected Executed");
    };
    // Run 级终态是取消；跨门 call 的 Unknown 事实绝不改记 Cancelled。
    assert_eq!(run_report.outcome, LoopOutcome::Interrupted);
    let turn = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns")[0]
        .clone();
    let facts = turn_facts(&assembly, &turn).await;
    assert!(facts.iter().any(|f| matches!(
        &f.fact,
        DurableFact::ToolOutcomeCommitted {
            outcome: ToolOutcome::OutcomeUnknown(_),
            ..
        }
    )));
    assert!(!facts.iter().any(|f| matches!(
        &f.fact,
        DurableFact::ToolOutcomeCommitted {
            outcome: ToolOutcome::Cancelled(_),
            ..
        }
    )));
    assert_eq!(
        entered.load(Ordering::SeqCst),
        1,
        "no re-execution after unknown"
    );
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_dispose_closes_run_and_removes_instance_without_deleting_facts() {
    let assembly = KernelAssembly::text_only(vec![text_round("first"), text_round("second")]).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-dispose");
    let receipt = facade
        .run_agent(request("session-dispose", "hello"))
        .await
        .expect("run");
    facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    let turn = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns")[0]
        .clone();
    let facts_before = turn_facts(&assembly, &turn).await.len();

    facade.dispose(&session).await.expect("dispose");
    assert_eq!(facade.status(&session).unwrap_err(), AgentError::NotFound);
    assert!(facade.list().expect("list").is_empty());
    // 耐久事实保留。
    assert_eq!(turn_facts(&assembly, &turn).await.len(), facts_before);
    //  dispose 后重建实例：新代次。
    let second = facade
        .run_agent(request("session-dispose", "second"))
        .await
        .expect("run again");
    assert!(
        second.instance_id.as_str().contains("-i2"),
        "new generation after dispose"
    );
    assert_ne!(second.submission_id, receipt.submission_id);
    facade
        .wait_submission(&session, &second.submission_id)
        .await
        .expect("wait second");
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 2);
    // 未登记会话 dispose：NotFound。
    assert_eq!(
        facade
            .dispose(&SessionId::new("session-missing"))
            .await
            .unwrap_err(),
        AgentError::NotFound
    );
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_dispose_live_run_converges_before_removal() {
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-dispose-live");
    let _receipt = facade
        .run_agent(request("session-dispose-live", "hello"))
        .await
        .expect("run");
    wait_stream_started(&assembly).await;
    let turn = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns")[0]
        .clone();
    facade.dispose(&session).await.expect("dispose live");
    // close 后终态 Run 离开恢复扫描：终态证据从耐久事实读取（事实不删除）。
    let facts = turn_facts(&assembly, &turn).await;
    assert!(facts.iter().any(|f| matches!(
        &f.fact,
        DurableFact::RunTerminal {
            terminal: RunTerminal::Cancelled
        }
    )));
    assert_eq!(facade.status(&session).unwrap_err(), AgentError::NotFound);
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_shutdown_abort_active_closes_gate_and_converges() {
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-shutdown");
    let receipt = facade
        .run_agent(request("session-shutdown", "hello"))
        .await
        .expect("run");
    wait_stream_started(&assembly).await;

    facade
        .shutdown(ShutdownMode::AbortActive)
        .await
        .expect("shutdown");
    assert_eq!(facade.lifecycle(), RuntimeLifecycle::Closed);
    // 门禁关闭：新输入拒绝。
    assert_eq!(
        facade
            .run_agent(request("session-shutdown", "next"))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
    // 已收束 Run 的真实报告仍可领取。
    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!(
            "expected Executed after abort-active convergence, got {:?}",
            report.outcome
        );
    };
    assert_eq!(run.outcome, LoopOutcome::Interrupted);
    assert!(report.abort_requested);
    // 注册表清空；幂等 shutdown。
    assert_eq!(facade.status(&session).unwrap_err(), AgentError::NotFound);
    facade
        .shutdown(ShutdownMode::AbortActive)
        .await
        .expect("shutdown again");
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_queued_steer_maps_queued_and_waits_successor() {
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round("need approval", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
            text_round("queued echo"),
            text_round("second queued echo"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-queued");
    let first = facade
        .run_agent(request("session-queued", "hello"))
        .await
        .expect("run");
    let run = core_contracts::agent_kernel::RunId::new(started_run(&first));
    wait_state(&facade, &run, RunState::WaitingExternal).await;

    // steer=Some(false)：排队受理（v2 Queued 语义）。
    let mut queued_request = request("session-queued", "queued input");
    queued_request.steer = Some(false);
    let queued = facade.run_agent(queued_request).await.expect("queued run");
    let RunDisposition::Queued { position } = queued.disposition else {
        panic!("expected Queued, got {:?}", queued.disposition);
    };
    assert_eq!(position, 1);
    assert_ne!(queued.submission_id, first.submission_id);

    let mut second_request = request("session-queued", "second queued input");
    second_request.steer = Some(false);
    let second = facade
        .run_agent(second_request)
        .await
        .expect("second queued run");
    assert!(matches!(
        second.disposition,
        RunDisposition::Queued { position: 2 }
    ));

    // 收束当前 Run：Denied 后显式接管；内核 finalize 自动接纳排队后继。
    let turn = facade
        .identity()
        .turns_for_session(&session)
        .expect("turns")[0]
        .clone();
    answer_approval(&assembly, &turn, ApprovalState::Denied).await;
    facade
        .host_adapter()
        .resume(&session)
        .await
        .expect("resume");
    let first_report = facade
        .wait_submission(&session, &first.submission_id)
        .await
        .expect("wait first");
    assert!(matches!(
        first_report.outcome,
        SubmissionOutcome::Executed(_)
    ));

    // Waiting out of order must return the successor for each operation.
    let second_report = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        facade.wait_submission(&session, &second.submission_id),
    )
    .await
    .expect("second successor settled")
    .expect("wait second queued");
    let SubmissionOutcome::Executed(second_run_report) = &second_report.outcome else {
        panic!("expected second successor, got {:?}", second_report.outcome);
    };
    assert_eq!(
        second_run_report.reply.as_deref(),
        Some("second queued echo")
    );

    let queued_report = facade
        .wait_submission(&session, &queued.submission_id)
        .await
        .expect("wait queued");
    let SubmissionOutcome::Executed(run_report) = &queued_report.outcome else {
        panic!(
            "expected Executed successor, got {:?}",
            queued_report.outcome
        );
    };
    assert_eq!(run_report.outcome, LoopOutcome::Completed);
    assert_eq!(run_report.reply.as_deref(), Some("queued echo"));
    assert_ne!(
        queued_report
            .run_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        Some(started_run(&first)),
        "successor must be a distinct run"
    );
    assert_ne!(queued_report.run_id, second_report.run_id);
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 4);
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_run_agent_validation_parity_with_v2() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let facade = build_facade(&assembly);
    assert_eq!(
        facade.run_agent(request("s", "   ")).await.unwrap_err(),
        AgentError::InvalidInput
    );
    assert_eq!(
        facade.run_agent(request("  ", "hello")).await.unwrap_err(),
        AgentError::InvalidInput
    );
    let mut bad_model = request("s", "hello");
    bad_model.agent_options.presenter.model =
        Some(agent_runtime_contracts::execution_and_scheduling::ModelRef::new("", "m"));
    assert_eq!(
        facade.run_agent(bad_model).await.unwrap_err(),
        AgentError::InvalidInput
    );
    // 拒绝的输入不产生内核接纳。
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 0);
    assert!(facade.identity().links().expect("links").is_empty());
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_wait_submission_unknown_identities_are_stable_errors() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let facade = build_facade(&assembly);
    let session = SessionId::new("session-errors");
    let unknown_submission =
        agent_runtime_contracts::execution_and_scheduling::SubmissionId::new("missing");
    assert_eq!(
        facade
            .wait_submission(&session, &unknown_submission)
            .await
            .unwrap_err(),
        AgentError::NotFound
    );
    let receipt = facade
        .run_agent(request("session-errors", "hello"))
        .await
        .expect("run");
    assert_eq!(
        facade
            .wait_submission(&session, &unknown_submission)
            .await
            .unwrap_err(),
        AgentError::UnknownId
    );
    facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assembly.retire().await;
}

#[tokio::test]
async fn sdv_legacy_waterfalls_observe_real_agent_context_through_facade() {
    use agent_runtime_contracts::execution_and_scheduling::{LoopOutcome, SubmissionOutcome};
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        LoopLifecycleWaterfall, LoopPhaseWaterfall,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::{
        LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook,
    };
    use cordis_plugin_sdk::Listener;

    let assembly = KernelAssembly::text_only(vec![text_round("legacy hooks")]).await;
    let phases = Arc::new(std::sync::Mutex::new(Vec::new()));
    let lifecycle = Arc::new(std::sync::Mutex::new(Vec::new()));
    struct LegacyHookPlugin {
        phases: Arc<
            std::sync::Mutex<
                Vec<(
                    agent_runtime_contracts::execution_and_scheduling::Phase,
                    Option<agent_runtime_contracts::execution_and_scheduling::PhaseResult>,
                )>,
            >,
        >,
        lifecycle: Arc<std::sync::Mutex<Vec<LoopLifecycleStage>>>,
    }
    impl cordis_plugin_sdk::Plugin for LegacyHookPlugin {
        type Config = Self;
        type Input = Self;
        type PrepareError = std::convert::Infallible;
        type ApplyError = cordis_plugin_sdk::ResourceError;
        fn name(&self) -> &str {
            "test.legacy-loop-hooks"
        }
        fn prepare(&self, config: Self) -> Result<Self, Self::PrepareError> {
            Ok(config)
        }
        fn inject(&self, _: &Self) -> cordis_plugin_sdk::InjectSpec {
            cordis_plugin_sdk::InjectSpec::none()
        }
        async fn apply(
            &self,
            ctx: cordis_plugin_sdk::PluginRunContext,
            input: &Self,
        ) -> Result<(), Self::ApplyError> {
            let phases = input.phases.clone();
            ctx.on::<LoopPhaseWaterfall>(Listener::around(move |_, hook: LoopPhaseHook, next| {
                let phases = phases.clone();
                Box::pin(async move {
                    assert_eq!(hook.payload.agent_context.agent_id.as_str(), "legacy-hooks");
                    phases.lock().unwrap().push((hook.phase, hook.result));
                    next.run(hook).await
                })
            }))?;
            let lifecycle = input.lifecycle.clone();
            ctx.on::<LoopLifecycleWaterfall>(Listener::around(
                move |_, hook: LoopLifecycleHook, next| {
                    let lifecycle = lifecycle.clone();
                    Box::pin(async move {
                        lifecycle.lock().unwrap().push(hook.stage);
                        next.run(hook).await
                    })
                },
            ))?;
            Ok(())
        }
    }
    assembly
        .runtime
        .context()
        .plugin(
            LegacyHookPlugin {
                phases: phases.clone(),
                lifecycle: lifecycle.clone(),
            },
            LegacyHookPlugin {
                phases: phases.clone(),
                lifecycle: lifecycle.clone(),
            },
        )
        .await
        .unwrap();
    let facade = build_facade(&assembly);
    let session = SessionId::from("legacy-hooks");
    let receipt = facade
        .run_agent(request("legacy-hooks", "hello extensions"))
        .await
        .unwrap();
    let run_id = started_run(&receipt);
    let report = facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, SubmissionOutcome::Executed(_)),
        "{report:?}"
    );
    assert_eq!(
        cutover_support::wait_terminal(
            facade.host_adapter(),
            &core_contracts::agent_kernel::RunId::new(run_id)
        )
        .await,
        RunTerminal::Completed
    );
    let phases = phases.lock().unwrap();
    assert!(phases.contains(&(
        agent_runtime_contracts::execution_and_scheduling::Phase::ContextAssembly,
        None
    )));
    assert!(phases.contains(&(
        agent_runtime_contracts::execution_and_scheduling::Phase::ModelRequest,
        Some(agent_runtime_contracts::execution_and_scheduling::PhaseResult::Completed)
    )));
    assert!(
        lifecycle
            .lock()
            .unwrap()
            .contains(&LoopLifecycleStage::BeforeLoopEnd)
    );
    drop(phases);
    assembly.retire().await;
}
