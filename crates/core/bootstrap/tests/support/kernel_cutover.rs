//! PR-8 切流测试夹具：可控 v2 边界（真实门禁＋写入计数）、门控取消工具
//! （跨门后取消→真实 Unknown 回执）、一致性证据构造（真实内核执行＋PR-7
//! 比较器＋PR-8 只读导入）。仅供测试，不接入公开执行入口。
#![allow(dead_code)]

#[path = "kernel_assembly.rs"]
pub mod kernel_assembly;
#[path = "migration_legacy.rs"]
pub mod migration_legacy;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    HistoryQuery, RunHandle, RunState, RunStore, RunTerminal,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, VisibilityStatus,
};
use codeagent_plugin_agent_kernel::digest;
use core_bootstrap::cutover::{
    CutoverConfig, CutoverError, LegacyBoundary, LegacyInflight, WriteEntryState, WriteProbe,
};
use core_bootstrap::dual_read::{
    self, DualReadInput, DualReadReport, KernelRunProjection, LegacyRunProjection,
};
use core_bootstrap::host_adapter::{
    HostPromptDisposition, HostPromptReceipt, IdentityLink, KernelHostAdapter,
};
use core_bootstrap::migration::{ImportReport, LegacyFactReader, MigrationCoordinator};
use core_contracts::agent_kernel::{FactEnvelope, RunId};
use core_contracts::{SessionId, TurnId};
use futures_util::future::BoxFuture;
use migration_legacy::{Fixtures, empty_kernel};
use serde_json::json;
use tokio::sync::Notify;
use tool_execution_contracts::{
    ToolDefinition, ToolExecutionMode, ToolExecutionModeResolver, ToolExecutor, ToolName,
    ToolOutputDescriptor, ToolResult, ToolRuntimeError,
};

/// 启用机制的测试配置（生产默认 OFF）。
pub fn enabled_config() -> CutoverConfig {
    CutoverConfig {
        enabled: true,
        ..Default::default()
    }
}

/// 可控 v2 边界夹具：真实门禁语义＋业务写入计数。
///
/// 关闭/撤销后写探测拒绝且不计业务写入；回滚恢复开放后，已切流 Turn 仍拒绝。
/// 负向旋钮：close_settles=false 保留在途（排水未完成）；inflight 可注入。
pub struct FixtureBoundary {
    inner: Mutex<Sim>,
}

struct Sim {
    entry: WriteEntryState,
    owned: BTreeSet<String>,
    business_writes: u64,
    rejected_probes: u64,
    active_runs: Vec<String>,
    crossed_gate_unresolved: Vec<String>,
    pending_approvals: Vec<String>,
    close_settles: bool,
}

impl FixtureBoundary {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Sim {
                entry: WriteEntryState::Open,
                owned: BTreeSet::new(),
                business_writes: 0,
                rejected_probes: 0,
                active_runs: Vec::new(),
                crossed_gate_unresolved: Vec::new(),
                pending_approvals: Vec::new(),
                close_settles: true,
            }),
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Sim>, CutoverError> {
        self.inner
            .lock()
            .map_err(|_| CutoverError::Boundary("fixture boundary lock poisoned".to_owned()))
    }

    pub fn entry(&self) -> WriteEntryState {
        self.lock()
            .map(|sim| sim.entry)
            .unwrap_or(WriteEntryState::Open)
    }

    pub fn business_writes(&self) -> u64 {
        self.lock().map(|sim| sim.business_writes).unwrap_or(0)
    }

    pub fn rejected_probes(&self) -> u64 {
        self.lock().map(|sim| sim.rejected_probes).unwrap_or(0)
    }

    pub fn set_inflight(&self, active: Vec<String>, unresolved: Vec<String>, pending: Vec<String>) {
        if let Ok(mut sim) = self.lock() {
            sim.active_runs = active;
            sim.crossed_gate_unresolved = unresolved;
            sim.pending_approvals = pending;
        }
    }

    pub fn set_close_settles(&self, settles: bool) {
        if let Ok(mut sim) = self.lock() {
            sim.close_settles = settles;
        }
    }
}

impl LegacyBoundary for FixtureBoundary {
    fn close_new_work<'a>(&'a self, _s: &'a SessionId) -> BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            let mut sim = self.lock()?;
            sim.entry = WriteEntryState::Closed;
            if sim.close_settles {
                // 平滑排水：已接纳 Run 按真实回执收束，跨门调用取得回执或未知。
                sim.active_runs.clear();
                sim.crossed_gate_unresolved.clear();
            }
            Ok(())
        })
    }

    fn retire_write_entry<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            self.lock()?.entry = WriteEntryState::Retired;
            Ok(())
        })
    }

    fn reopen_new_work<'a>(&'a self, _s: &'a SessionId) -> BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            // 恢复新独立边界接纳；已切流 Turn 写权不恢复（owned 保留）。
            self.lock()?.entry = WriteEntryState::Open;
            Ok(())
        })
    }

    fn write_entry<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> BoxFuture<'a, Result<WriteEntryState, CutoverError>> {
        Box::pin(async move { Ok(self.lock()?.entry) })
    }

    fn probe_write<'a>(
        &'a self,
        _s: &'a SessionId,
        turn: &'a TurnId,
    ) -> BoxFuture<'a, Result<WriteProbe, CutoverError>> {
        Box::pin(async move {
            let mut sim = self.lock()?;
            if sim.entry != WriteEntryState::Open || sim.owned.contains(turn.as_str()) {
                sim.rejected_probes = sim
                    .rejected_probes
                    .checked_add(1)
                    .ok_or_else(|| CutoverError::Boundary("probe counter overflow".to_owned()))?;
                Ok(WriteProbe::Rejected)
            } else {
                sim.business_writes = sim
                    .business_writes
                    .checked_add(1)
                    .ok_or_else(|| CutoverError::Boundary("write counter overflow".to_owned()))?;
                Ok(WriteProbe::Accepted)
            }
        })
    }

    fn mark_kernel_owned<'a>(
        &'a self,
        _s: &'a SessionId,
        turns: &'a [TurnId],
    ) -> BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            let mut sim = self.lock()?;
            for turn in turns {
                sim.owned.insert(turn.as_str().to_owned());
            }
            Ok(())
        })
    }

    fn inflight<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> BoxFuture<'a, Result<LegacyInflight, CutoverError>> {
        Box::pin(async move {
            let sim = self.lock()?;
            Ok(LegacyInflight {
                active_runs: sim.active_runs.clone(),
                crossed_gate_unresolved: sim.crossed_gate_unresolved.clone(),
                pending_approvals: sim.pending_approvals.clone(),
            })
        })
    }
}

/// 门控取消工具：跨门进入工具体后等待取消，无可信结果→真实 Unknown 回执。
///
/// 与 counting_tool 同名/同描述/同 schema，使能力键与目录摘要对齐。
/// entered 计工具体进入次数（副作用证据）；取消后不产生完成结果。
pub fn cancelling_tool(
    name: &str,
    entered: Arc<AtomicUsize>,
    started: Arc<Notify>,
    mode: ToolExecutionMode,
) -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(move |execution| {
        let entered = entered.clone();
        let started = started.clone();
        let token = execution
            .prepared()
            .context()
            .request()
            .cancellation_token
            .clone();
        Box::pin(async move {
            entered.fetch_add(1, Ordering::SeqCst);
            started.notify_one();
            token.cancelled().await;
            Err(ToolRuntimeError::Cancelled)
        })
    });
    let resolver: ToolExecutionModeResolver = Arc::new(move |_| Ok(mode));
    let descriptor: ToolOutputDescriptor = Arc::new(|raw| {
        raw.value()
            .as_str()
            .map(ToolResult::text)
            .ok_or_else(|| ToolRuntimeError::Execution {
                detail: "fixture expected raw text".into(),
            })
    });
    ToolDefinition::new(
        ToolName::new(name).expect("fixture tool name"),
        "Arbitrary registered tool",
        json!({"type":"object"}),
        vec![],
        Some(resolver),
        executor,
        descriptor,
    )
    .expect("fixture tool definition")
}

/// 两侧共用的同一逻辑输入：模型路由与脚本 ModelPort 的固定路由一致。
pub fn request(session: &str, text: &str) -> RunAgentRequest {
    let mut options = AgentOptions::new(session.into(), "assistant");
    options.presenter.model = Some(
        agent_runtime_contracts::execution_and_scheduling::ModelRef::new("script", "script-model"),
    );
    RunAgentRequest::new(SessionId::new(session), Prompt::text(text), options)
}

pub async fn wait_terminal(adapter: &KernelHostAdapter, run_id: &RunId) -> RunTerminal {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = adapter.snapshot(run_id.clone()).await.expect("snapshot");
        if let RunState::Terminated(terminal) = snapshot.state {
            return terminal;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not terminate"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub async fn wait_state(adapter: &KernelHostAdapter, run_id: &RunId, target: RunState) {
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

pub async fn assembly_facts(
    assembly: &kernel_assembly::KernelAssembly,
    turn: &TurnId,
) -> Vec<FactEnvelope> {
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

/// 一致性证据：真实内核执行＋PR-7 比较器＋PR-8 只读导入。
pub struct Evidence {
    pub dual: DualReadReport,
    pub import: ImportReport,
    pub receipt: HostPromptReceipt,
    pub handle: RunHandle,
}

/// 等待门控模型流开始（物理发送计数达到 n）。
pub async fn wait_sends(assembly: &kernel_assembly::KernelAssembly, n: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while assembly.sends.load(Ordering::SeqCst) < n {
        assert!(
            tokio::time::Instant::now() < deadline,
            "model stream did not start"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 以一次真实内核 Run 构造武装证据。legacy_reply 与 reply 一致→双读一致；
/// 故意分歧→双读不一致（负向控制）。legacy 投影为受控夹具（v2 真实执行
/// 的一致性证据见 PR-7 agent_kernel_dual_read.rs）。
pub async fn consistency_evidence(
    adapter: &KernelHostAdapter,
    session: &SessionId,
    prompt_key: &str,
    input: &str,
    _reply: &str,
    legacy_reply: &str,
    fixtures: &Fixtures,
) -> Evidence {
    let receipt = adapter
        .prompt(request(session.as_str(), input), Some(prompt_key))
        .await
        .expect("kernel prompt maps");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("evidence prompt must start a new turn");
    };
    let handle = handle.clone();
    let terminal = wait_terminal(adapter, &handle.run_id).await;
    assert_eq!(
        terminal,
        RunTerminal::Completed,
        "evidence run must complete"
    );
    evidence_from_run(
        adapter,
        session,
        prompt_key,
        &receipt,
        &handle,
        legacy_reply,
        fixtures,
    )
    .await
}

/// 从已完成 Run 构造证据（不再发起执行）；供门控装配手动放行后复用。
pub async fn evidence_from_run(
    adapter: &KernelHostAdapter,
    session: &SessionId,
    prompt_key: &str,
    receipt: &HostPromptReceipt,
    handle: &RunHandle,
    legacy_reply: &str,
    fixtures: &Fixtures,
) -> Evidence {
    let terminal = wait_terminal(adapter, &handle.run_id).await;
    let kernel_reply = adapter
        .committed_reply(&receipt.turn_id, &handle.run_id)
        .await
        .expect("reply projection");
    let snapshot = adapter
        .snapshot(handle.run_id.clone())
        .await
        .expect("snapshot");
    let status = adapter.status(session).await.expect("status");
    let v2_run_id = format!("v2-run-{prompt_key}");
    adapter
        .identity()
        .register_link(IdentityLink {
            legacy_kind: "v2_run".to_owned(),
            legacy_id: v2_run_id.clone(),
            turn_id: Some(receipt.turn_id.clone()),
            run_id: Some(handle.run_id.clone()),
            mapping_reason: "cutover consistency evidence cross link".to_owned(),
        })
        .expect("cross link");
    let legacy = LegacyRunProjection {
        session_id: session.as_str().to_owned(),
        submission_id: format!("sub-{prompt_key}"),
        run_id: Some(v2_run_id),
        reply_digest: Some(dual_read::reply_digest(legacy_reply)),
        terminal: dual_read::TerminalCategory::Completed,
        visibility: VisibilityStatus::Idle,
    };
    let kernel = KernelRunProjection {
        turn_id: receipt.turn_id.as_str().to_owned(),
        run_id: handle.run_id.as_str().to_owned(),
        operation_id: receipt.operation_id.as_str().to_owned(),
        binding_digest: digest::run_binding_digest(&snapshot.binding)
            .expect("binding digest")
            .value,
        reply_digest: kernel_reply.as_deref().map(dual_read::reply_digest),
        terminal: dual_read::terminal_from_kernel(terminal),
        visibility: status.status,
    };
    let dual = dual_read::compare(DualReadInput {
        legacy: &legacy,
        kernel: &kernel,
        identity: adapter.identity(),
        session_id: session,
        prompt_key,
        expected_binding_digest: &receipt.binding_digest,
    })
    .expect("comparison runs");
    let migration = MigrationCoordinator::new(
        adapter.shared_identity(),
        LegacyFactReader::new(fixtures.sources()),
    );
    let import = migration
        .import_session(session, &empty_kernel())
        .expect("import");
    Evidence {
        dual,
        import,
        receipt: receipt.clone(),
        handle: handle.clone(),
    }
}
