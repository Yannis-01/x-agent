//! PR-8 切流协调器集成测试（sdv_）：默认 OFF、武装门控（双读不一致/迁移
//! 冲突拒绝）、排水不双执行、跨门 Unknown 不改 Cancelled、在途审批不伪造
//! 终态、切流换 fence 旧写入口拒绝、回滚不删新事实、回滚后再切流需再双读。
//!
//! kernel 侧经真实四端口装配＋脚本模型/工具驱动；v2 侧经可控边界夹具（真实
//! 门禁＋写入计数）。公开 HTTP 入口不参与（不在生产启用）。

#[path = "support/kernel_cutover.rs"]
mod cutover_support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_runtime_contracts::agent_kernel::{ResumeRun, RunState, RunStore, RunTerminal};
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use codeagent_plugin_agent_kernel::digest;
use codeagent_plugin_authorization_and_approval::gateway::RiskLevel;
use core_bootstrap::cutover::{
    ConvergedState, CutoverConfig, CutoverCoordinator, CutoverError, CutoverPhase, LegacyBoundary,
    WriteEntryState, WriteProbe,
};
use core_bootstrap::dual_read::DualReadReport;
use core_bootstrap::host_adapter::{HostPromptDisposition, KernelHostAdapter, turn_id_for};
use core_bootstrap::migration::{LegacyEffectState, LegacyFactReader, MigrationCoordinator};
use core_contracts::SessionId;
use core_contracts::agent_kernel::{
    CommitFacts, DurableFact, FactId, FactKind, KernelErrorCode, NewFact, OperationId, Revision,
    Timestamp, ToolOutcome,
};
use cutover_support::kernel_assembly::{KernelAssembly, binding_facts, text_round, tool_round};
use cutover_support::migration_legacy::{
    Fixtures, effect_record, empty_kernel, full_fixture, session as legacy_session,
};
use cutover_support::*;
use serde_json::json;
use tokio::sync::Notify;
use tool_execution_contracts::ToolExecutionMode as RuntimeMode;

fn build(
    assembly: &KernelAssembly,
    config: CutoverConfig,
) -> (
    Arc<KernelHostAdapter>,
    Arc<FixtureBoundary>,
    CutoverCoordinator,
) {
    let adapter = Arc::new(assembly.facade(binding_facts(assembly.catalog_digest.clone())));
    let boundary = Arc::new(FixtureBoundary::new());
    let coordinator = CutoverCoordinator::new(config, boundary.clone(), adapter.clone());
    (adapter, boundary, coordinator)
}

fn clean_dual(session: &SessionId) -> DualReadReport {
    DualReadReport {
        schema_version: 1,
        session_id: session.as_str().to_owned(),
        prompt_key: "p1".to_owned(),
        consistent: true,
        cutover_blocked: false,
        checks: Vec::new(),
        mismatches: Vec::new(),
    }
}

/// 默认 OFF：拒绝武装、不切流，v2 写入口保持权威开放。
#[tokio::test]
async fn sdv_default_off_never_switches() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let (adapter, boundary, coordinator) = build(&assembly, CutoverConfig::default());
    let session = SessionId::new("session-off");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    assert!(matches!(
        coordinator.arm(&session, "op-1", &evidence.dual, &evidence.import),
        Err(CutoverError::Disabled)
    ));
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Idle
    );
    assert!(matches!(
        coordinator.begin_drain(&session).await,
        Err(CutoverError::InvalidTransition { .. })
    ));
    assert!(matches!(
        coordinator.switch(&session).await,
        Err(CutoverError::InvalidTransition { .. })
    ));
    assert_eq!(boundary.entry(), WriteEntryState::Open);
    let probe = boundary
        .probe_write(&session, &evidence.receipt.turn_id)
        .await
        .expect("probe");
    assert_eq!(probe, WriteProbe::Accepted);
    assert_eq!(boundary.business_writes(), 1);
    assembly.retire().await;
}

/// 双读不一致拒绝武装（真实内核执行＋故意分歧的 legacy 投影）。
#[tokio::test]
async fn sdv_arm_rejects_divergent_dual_read() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-divergent");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "divergent reply",
        &fixtures,
    )
    .await;
    assert!(!evidence.dual.consistent);
    assert!(evidence.dual.cutover_blocked);
    assert!(matches!(
        coordinator.arm(&session, "op-1", &evidence.dual, &evidence.import),
        Err(CutoverError::DualReadInconsistent)
    ));
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Idle
    );
    assert_eq!(boundary.entry(), WriteEntryState::Open);
    assembly.retire().await;
}

/// 迁移冲突拒绝武装（PR-8 重复副作用夹具）。
#[tokio::test]
async fn sdv_arm_rejects_migration_conflicts() {
    let fixtures = full_fixture();
    fixtures.effects.0.lock().expect("lock").push(effect_record(
        "inv-2",
        "turn-legacy-1",
        "approval-1",
        LegacyEffectState::Confirmed,
        Some("reference-2"),
    ));
    let session = legacy_session();
    let assembly = KernelAssembly::text_only(Vec::new()).await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let migration = MigrationCoordinator::new(
        adapter.shared_identity(),
        LegacyFactReader::new(fixtures.sources()),
    );
    let import = migration
        .import_session(&session, &empty_kernel())
        .expect("import");
    assert!(import.cutover_blocked);
    assert!(matches!(
        coordinator.arm(&session, "op-1", &clean_dual(&session), &import),
        Err(CutoverError::MigrationConflicts)
    ));
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Idle
    );
    assert_eq!(boundary.entry(), WriteEntryState::Open);
    assembly.retire().await;
}

/// 排水＋切流不双执行：已完成工具 Run 的副作用计数与发送计数不变。
#[tokio::test]
async fn sdv_drain_and_switch_no_double_execution() {
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let assembly = KernelAssembly::with_tools(
        vec![
            text_round("echo: hello"),
            tool_round("work", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
        ],
        &tools,
        RiskLevel::Low,
    )
    .await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-no-double");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    let receipt_b = adapter
        .prompt(request(session.as_str(), "work"), Some("work"))
        .await
        .expect("prompt b");
    let HostPromptDisposition::Started(handle_b) = &receipt_b.disposition else {
        panic!("starts")
    };
    let handle_b = handle_b.clone();
    assert_eq!(
        wait_terminal(&adapter, &handle_b.run_id).await,
        RunTerminal::Completed
    );
    assert_eq!(assembly.counters[0].load(Ordering::SeqCst), 1);
    let sends_before = assembly.sends.load(Ordering::SeqCst);

    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    assert_eq!(boundary.entry(), WriteEntryState::Closed);
    let drain = coordinator.converge(&session).await.expect("converge");
    assert!(drain.complete);
    assert!(drain.new_work_closed);
    assert_eq!(drain.kernel_runs.len(), 2);
    assert!(
        drain
            .kernel_runs
            .iter()
            .all(|r| matches!(r.state, ConvergedState::Terminated(RunTerminal::Completed)))
    );
    let receipt = coordinator.switch(&session).await.expect("switch");
    assert!(receipt.old_write_retired);
    assert!(receipt.protocol_unchanged);
    assert_eq!(boundary.entry(), WriteEntryState::Retired);
    // 不双执行：副作用与发送计数不变，旧侧无业务写入。
    assert_eq!(assembly.counters[0].load(Ordering::SeqCst), 1);
    assert_eq!(assembly.sends.load(Ordering::SeqCst), sends_before);
    assert_eq!(boundary.business_writes(), 0);
    assert!(boundary.rejected_probes() > 0);
    assembly.retire().await;
}

/// 排水收束活体 Run：经内核 cancel 收敛 Cancelled，不重发模型。
#[tokio::test]
async fn sdv_drain_cancels_live_run_without_resend() {
    let assembly = KernelAssembly::gated_text_rounds(vec![
        text_round("echo: hello"),
        text_round("echo: world"),
    ])
    .await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-live");
    let fixtures = Fixtures::new();
    // 证据 Run A：放行门控后完成。
    let receipt_a = adapter
        .prompt(request(session.as_str(), "hello"), Some("evidence"))
        .await
        .expect("prompt a");
    let HostPromptDisposition::Started(handle_a) = &receipt_a.disposition else {
        panic!("starts")
    };
    let handle_a = handle_a.clone();
    wait_sends(&assembly, 1).await;
    assembly.gate.as_ref().expect("gate").notify_waiters();
    assert_eq!(
        wait_terminal(&adapter, &handle_a.run_id).await,
        RunTerminal::Completed
    );
    let evidence = evidence_from_run(
        &adapter,
        &session,
        "evidence",
        &receipt_a,
        &handle_a,
        "echo: hello",
        &fixtures,
    )
    .await;
    // 活体 Run B：停留在模型流中。
    let receipt_b = adapter
        .prompt(request(session.as_str(), "world"), Some("live"))
        .await
        .expect("prompt b");
    let HostPromptDisposition::Started(handle_b) = &receipt_b.disposition else {
        panic!("starts")
    };
    let handle_b = handle_b.clone();
    wait_sends(&assembly, 2).await;

    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    let drain = coordinator.converge(&session).await.expect("converge");
    let b_conv = drain
        .kernel_runs
        .iter()
        .find(|r| r.run_id == handle_b.run_id)
        .expect("b converged");
    assert!(matches!(
        b_conv.state,
        ConvergedState::Terminated(RunTerminal::Cancelled)
    ));
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 2);
    let facts_b = assembly_facts(&assembly, &receipt_b.turn_id).await;
    assert!(
        !facts_b
            .iter()
            .any(|f| f.fact.kind() == FactKind::ModelResponseCommitted)
    );
    coordinator.switch(&session).await.expect("switch");
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 2);
    assert_eq!(boundary.business_writes(), 0);
    assembly.gate.as_ref().expect("gate").notify_waiters();
    assembly.retire().await;
}

/// 跨门收束：真实 Unknown 回执持久 OutcomeUnknown，绝不改记 Cancelled，不重执行。
#[tokio::test]
async fn sdv_crossed_gate_unknown_not_cancelled() {
    let entered = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let tool = cancelling_tool(
        "tool-u",
        entered.clone(),
        started.clone(),
        RuntimeMode::Exclusive,
    );
    let assembly = KernelAssembly::with_custom_tools(
        vec![
            text_round("echo: hello"),
            tool_round("work", &[("call-u", "tool-u", json!({"x":1}))]),
        ],
        vec![("tool-u", tool, RuntimeMode::Exclusive)],
        RiskLevel::Low,
    )
    .await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-unknown");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    let receipt_b = adapter
        .prompt(request(session.as_str(), "work"), Some("work"))
        .await
        .expect("prompt b");
    let HostPromptDisposition::Started(handle_b) = &receipt_b.disposition else {
        panic!("starts")
    };
    let handle_b = handle_b.clone();
    started.notified().await;
    assert_eq!(entered.load(Ordering::SeqCst), 1);

    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    let drain = coordinator.converge(&session).await.expect("converge");
    let b_conv = drain
        .kernel_runs
        .iter()
        .find(|r| r.run_id == handle_b.run_id)
        .expect("b converged");
    assert!(matches!(
        b_conv.state,
        ConvergedState::Terminated(RunTerminal::Cancelled)
    ));
    assert!(drain.unknown_calls.contains(&"call-u".to_owned()));
    let facts_b = assembly_facts(&assembly, &receipt_b.turn_id).await;
    assert!(facts_b.iter().any(|f| matches!(
        &f.fact,
        DurableFact::ToolOutcomeCommitted {
            outcome: ToolOutcome::OutcomeUnknown(_),
            ..
        }
    )));
    assert!(!facts_b.iter().any(|f| matches!(
        &f.fact,
        DurableFact::ToolOutcomeCommitted {
            outcome: ToolOutcome::Cancelled(_),
            ..
        }
    )));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    coordinator.switch(&session).await.expect("switch");
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 2);
    assert_eq!(boundary.business_writes(), 0);
    assembly.retire().await;
}

/// 在途审批导出待 resolve 续接，不伪造终态；切流换 fence 后仍等待、不执行。
#[tokio::test]
async fn sdv_pending_approval_exported_not_finalized() {
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let assembly = KernelAssembly::with_tools(
        vec![
            text_round("echo: hello"),
            tool_round("need approval", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-approval");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    let receipt_b = adapter
        .prompt(request(session.as_str(), "work"), Some("approval"))
        .await
        .expect("prompt b");
    let HostPromptDisposition::Started(handle_b) = &receipt_b.disposition else {
        panic!("starts")
    };
    let handle_b = handle_b.clone();
    wait_state(&adapter, &handle_b.run_id, RunState::WaitingExternal).await;

    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    let drain = coordinator.converge(&session).await.expect("converge");
    let b_conv = drain
        .kernel_runs
        .iter()
        .find(|r| r.run_id == handle_b.run_id)
        .expect("b converged");
    assert!(matches!(b_conv.state, ConvergedState::WaitingApproval));
    assert!(!drain.kernel_waiting.is_empty());
    assert!(drain.kernel_waiting.iter().all(|w| w.needs_manual_resolve));
    let facts_b = assembly_facts(&assembly, &receipt_b.turn_id).await;
    assert!(
        facts_b
            .iter()
            .any(|f| f.fact.kind() == FactKind::ApprovalPending)
    );
    assert!(
        !facts_b
            .iter()
            .any(|f| f.fact.kind() == FactKind::ApprovalResolved)
    );
    assert_eq!(assembly.counters[0].load(Ordering::SeqCst), 0);

    let receipt = coordinator.switch(&session).await.expect("switch");
    assert!(
        receipt
            .takeovers
            .iter()
            .any(|t| t.run_id == handle_b.run_id && t.fence_reissued)
    );
    // 接管后不执行、不伪造审批终态：审批仍待决，工具零执行。
    assert_eq!(assembly.counters[0].load(Ordering::SeqCst), 0);
    let facts_after = assembly_facts(&assembly, &receipt_b.turn_id).await;
    assert!(
        facts_after
            .iter()
            .any(|f| f.fact.kind() == FactKind::ApprovalPending)
    );
    assert!(
        !facts_after
            .iter()
            .any(|f| f.fact.kind() == FactKind::ApprovalResolved)
    );
    assert!(receipt.protocol_unchanged);
    assert_eq!(receipt.visibility_before, VisibilityStatus::RequiresAction);
    assert_eq!(boundary.entry(), WriteEntryState::Retired);
    assembly.retire().await;
}

/// 切流换 fence：旧代 fence 写入被 RunStore 拒绝；旧写入口撤销并真实拒绝。
#[tokio::test]
async fn sdv_switch_reissues_fence_and_old_write_rejected() {
    let tools = [("tool-a", RuntimeMode::Exclusive)];
    let assembly = KernelAssembly::with_tools(
        vec![
            text_round("echo: hello"),
            tool_round("need approval", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
        ],
        &tools,
        RiskLevel::High,
    )
    .await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-fence");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    let receipt_b = adapter
        .prompt(request(session.as_str(), "work"), Some("approval"))
        .await
        .expect("prompt b");
    let HostPromptDisposition::Started(handle_b) = &receipt_b.disposition else {
        panic!("starts")
    };
    let handle_b = handle_b.clone();
    wait_state(&adapter, &handle_b.run_id, RunState::WaitingExternal).await;
    let facts_b = assembly_facts(&assembly, &receipt_b.turn_id).await;
    let approval_id = facts_b
        .iter()
        .find_map(|f| match &f.fact {
            DurableFact::ApprovalPending { approval } => Some(approval.approval_id.clone()),
            _ => None,
        })
        .expect("approval id");

    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    coordinator.converge(&session).await.expect("converge");
    // 切流前取得旧代 fence（模拟旧代句柄持有者）。
    let snapshot = adapter
        .snapshot(handle_b.run_id.clone())
        .await
        .expect("snapshot");
    let binding_digest = digest::run_binding_digest(&snapshot.binding).expect("digest");
    let old_lease = assembly
        .store
        .resume(ResumeRun {
            schema_version: 1,
            turn_id: receipt_b.turn_id.clone(),
            run_id: handle_b.run_id.clone(),
            operation_id: OperationId::new("op-old-generation"),
            expected_revision: Revision(snapshot.revision),
            binding_digest: binding_digest.clone(),
            subject_digest: snapshot.binding.subject_digest.clone(),
            request_digest: digest::domain_digest(
                "test.old.gen",
                1,
                &json!({"run": handle_b.run_id.as_str()}),
            )
            .expect("digest"),
        })
        .await
        .expect("old lease");

    let receipt = coordinator.switch(&session).await.expect("switch");
    assert!(
        receipt
            .takeovers
            .iter()
            .any(|t| t.run_id == handle_b.run_id && t.fence_reissued)
    );
    // 旧 fence 写入被拒绝（StaleRun）。
    let current = adapter
        .snapshot(handle_b.run_id.clone())
        .await
        .expect("snapshot");
    let fact = DurableFact::WaitingExternal { approval_id };
    let commit = assembly
        .store
        .commit(CommitFacts {
            schema_version: 1,
            turn_id: receipt_b.turn_id.clone(),
            run_id: handle_b.run_id.clone(),
            expected_revision: Revision(current.revision),
            fencing_token: old_lease.fencing_token,
            binding_digest,
            operation_id: OperationId::new("op-fence-probe"),
            request_digest: digest::domain_digest("test.fence.probe", 1, &json!({"probe": true}))
                .expect("digest"),
            facts: vec![NewFact {
                fact_id: FactId::new("f-fence-probe"),
                kind: fact.kind(),
                payload_digest: digest::fact_payload_digest(&fact).expect("digest"),
                payload: fact,
                occurred_at: Timestamp("2026-01-01T00:00:00.000Z".to_owned()),
            }],
        })
        .await;
    assert!(matches!(commit, Err(error) if error.code == KernelErrorCode::StaleRun));
    // v2 旧写入口撤销并真实拒绝。
    assert_eq!(boundary.entry(), WriteEntryState::Retired);
    assert_eq!(
        boundary
            .probe_write(&session, &receipt_b.turn_id)
            .await
            .expect("probe"),
        WriteProbe::Rejected
    );
    assert_eq!(boundary.business_writes(), 0);
    assert!(boundary.rejected_probes() > 0);
    assembly.retire().await;
}

/// 回滚不删内核新事实、不改 Unknown；已切流 Turn 旧侧写权不恢复。
#[tokio::test]
async fn sdv_rollback_preserves_facts_and_unknown() {
    let entered = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let tool = cancelling_tool(
        "tool-u",
        entered.clone(),
        started.clone(),
        RuntimeMode::Exclusive,
    );
    let assembly = KernelAssembly::with_custom_tools(
        vec![
            text_round("echo: hello"),
            tool_round("work", &[("call-u", "tool-u", json!({"x":1}))]),
        ],
        vec![("tool-u", tool, RuntimeMode::Exclusive)],
        RiskLevel::Low,
    )
    .await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-rollback");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    let receipt_b = adapter
        .prompt(request(session.as_str(), "work"), Some("work"))
        .await
        .expect("prompt b");
    let HostPromptDisposition::Started(_handle_b) = &receipt_b.disposition else {
        panic!("starts")
    };
    started.notified().await;
    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    coordinator.converge(&session).await.expect("converge");
    coordinator.switch(&session).await.expect("switch");

    let turns = [evidence.receipt.turn_id.clone(), receipt_b.turn_id.clone()];
    let mut before_ids = BTreeSet::new();
    let mut unknown_before = 0usize;
    for turn in &turns {
        for fact in assembly_facts(&assembly, turn).await {
            before_ids.insert(fact.fact_id.as_str().to_owned());
            if matches!(
                &fact.fact,
                DurableFact::ToolOutcomeCommitted {
                    outcome: ToolOutcome::OutcomeUnknown(_),
                    ..
                }
            ) {
                unknown_before += 1;
            }
        }
    }
    let rollback = coordinator.rollback(&session).await.expect("rollback");
    assert!(rollback.restored_for_new_boundaries);
    assert!(!rollback.unknown_rewritten);
    assert!(rollback.reentry_requires_fresh_evidence);
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::RolledBack
    );
    assert_eq!(boundary.entry(), WriteEntryState::Open);
    assert_eq!(rollback.kernel_facts_preserved as usize, before_ids.len());
    // 事实保留，Unknown 不改 Cancelled。
    let mut after_ids = BTreeSet::new();
    let mut unknown_after = 0usize;
    let mut cancelled_after = 0usize;
    for turn in &turns {
        for fact in assembly_facts(&assembly, turn).await {
            after_ids.insert(fact.fact_id.as_str().to_owned());
            match &fact.fact {
                DurableFact::ToolOutcomeCommitted {
                    outcome: ToolOutcome::OutcomeUnknown(_),
                    ..
                } => unknown_after += 1,
                DurableFact::ToolOutcomeCommitted {
                    outcome: ToolOutcome::Cancelled(_),
                    ..
                } => cancelled_after += 1,
                _ => {}
            }
        }
    }
    assert!(before_ids.is_subset(&after_ids));
    assert_eq!(unknown_after, unknown_before);
    assert_eq!(cancelled_after, 0);
    // 已切流 Turn 旧侧写权不恢复；全新独立 Turn 可写。
    assert_eq!(
        boundary
            .probe_write(&session, &receipt_b.turn_id)
            .await
            .expect("probe"),
        WriteProbe::Rejected
    );
    let new_turn = turn_id_for(&session, "brand-new-task").expect("turn");
    assert_eq!(
        boundary
            .probe_write(&session, &new_turn)
            .await
            .expect("probe"),
        WriteProbe::Accepted
    );
    assembly.retire().await;
}

/// 回滚后再切流：旧操作拒绝，需新操作＋新双读核对一致方可再武装。
#[tokio::test]
async fn sdv_reentry_requires_fresh_dual_read() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("echo: hello"),
        text_round("echo: next"),
        text_round("echo: third"),
    ])
    .await;
    let (adapter, _boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-reentry");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    coordinator.converge(&session).await.expect("converge");
    coordinator.switch(&session).await.expect("switch");
    coordinator.rollback(&session).await.expect("rollback");
    // 旧操作身份已消费：再进入拒绝。
    assert!(matches!(
        coordinator.arm(&session, "op-1", &evidence.dual, &evidence.import),
        Err(CutoverError::StaleEvidence)
    ));
    // 新操作但双读不一致：拒绝。
    let divergent = consistency_evidence(
        &adapter,
        &session,
        "evidence-2",
        "next",
        "echo: next",
        "different",
        &fixtures,
    )
    .await;
    assert!(!divergent.dual.consistent);
    assert!(matches!(
        coordinator.arm(&session, "op-2", &divergent.dual, &divergent.import),
        Err(CutoverError::DualReadInconsistent)
    ));
    // 新操作＋新双读一致：再武装并再切流。
    let fresh = consistency_evidence(
        &adapter,
        &session,
        "evidence-3",
        "third",
        "echo: third",
        "echo: third",
        &fixtures,
    )
    .await;
    assert!(fresh.dual.consistent);
    coordinator
        .arm(&session, "op-3", &fresh.dual, &fresh.import)
        .expect("re-arm");
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Armed
    );
    coordinator.begin_drain(&session).await.expect("drain");
    coordinator.converge(&session).await.expect("converge");
    coordinator.switch(&session).await.expect("re-switch");
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Switched
    );
    assembly.retire().await;
}

/// 排水未完成（边界仍有未收束跨门调用）阻止切流；收束后可切流。
#[tokio::test]
async fn sdv_drain_incomplete_blocks_switch() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let (adapter, boundary, coordinator) = build(&assembly, enabled_config());
    let session = SessionId::new("session-incomplete");
    let fixtures = Fixtures::new();
    let evidence = consistency_evidence(
        &adapter,
        &session,
        "evidence",
        "hello",
        "echo: hello",
        "echo: hello",
        &fixtures,
    )
    .await;
    boundary.set_close_settles(false);
    boundary.set_inflight(Vec::new(), vec!["call-x".to_owned()], Vec::new());
    coordinator
        .arm(&session, "op-1", &evidence.dual, &evidence.import)
        .expect("arm");
    coordinator.begin_drain(&session).await.expect("drain");
    assert!(matches!(
        coordinator.converge(&session).await,
        Err(CutoverError::DrainIncomplete(_))
    ));
    assert!(matches!(
        coordinator.switch(&session).await,
        Err(CutoverError::DrainIncomplete(_))
    ));
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Draining
    );
    boundary.set_inflight(Vec::new(), Vec::new(), Vec::new());
    let drain = coordinator.converge(&session).await.expect("converge");
    assert!(drain.complete);
    coordinator.switch(&session).await.expect("switch");
    assert_eq!(
        coordinator.phase(&session).expect("phase"),
        CutoverPhase::Switched
    );
    assembly.retire().await;
}
