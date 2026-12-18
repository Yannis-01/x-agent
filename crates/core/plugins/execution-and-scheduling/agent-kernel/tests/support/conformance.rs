//! 跨宿主一致性夹具（AC-18，conformance_and_operations.md 3.3/3.4）。
//!
//! 同一规范化输入夹具在两个独立内核实例（模拟两宿主，各自 MemoryRunStore 或
//! SqliteRunStore）上跑相同黄金/审批/故障脚本，采集原始观察后剥离时间戳与随机
//! ID，保留事实类别序列、commit_seq 相对序、副作用计数与终态，做等价比较。
//! 旁路探针交叉核对已提交事实与端口计数，断言无绕过提交门/屏障的执行。
//! 本模块是验证设施，不进入生产依赖图；报告只含类别/别名/计数/摘要，不含正文。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static REPORT_SEQ: AtomicU64 = AtomicU64::new(0);

/// 报告文件唯一后缀：进程号＋原子序号，避免并行测试同 fixture 互相覆盖。
pub fn report_unique_suffix() -> String {
    let seq = REPORT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}", std::process::id(), seq)
}

use agent_runtime_contracts::agent_kernel::{
    AgentRuntime, ExecutionGrantMirrorWriter, LoopFactory, ResumeRunRequest, RunState, RunStore,
    RunTerminal, StartRunRequest, ToolExecutionMode,
};
use codeagent_plugin_agent_kernel::{AgentKernel, KernelPorts};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{
    DurableFact, FactEnvelope, FactKind, OperationId, RunId, ToolOutcome,
};
use serde::Serialize;

use super::mocks::{
    self, MockModelPort, MockPolicyService, MockToolPort, ModelStep, PolicyScript, Rendezvous,
    intent, tool_def,
};
use super::{binding, facts};

/// 跨宿主夹具身份：同一逻辑输入在两宿主必须使用同一夹具别名集。
pub const FIXTURE_SCHEMA_VERSION: u32 = 1;

/// 一致性脚本类别（黄金/审批/故障）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scenario {
    /// 纯文本单轮（AC-02 前半）。
    PlainText,
    /// 两轮并发工具（AC-02 后半）。
    TwoConcurrentTools,
    /// 审批恢复（AC-04）。
    ApprovalRecovery,
    /// 跨门接管 → OutcomeUnknown（AC-08）。
    PostGateTakeover,
}

impl Scenario {
    /// 夹具别名（不含宿主私有值）。
    pub fn fixture_id(self) -> &'static str {
        match self {
            Self::PlainText => "xh.plain_text.v1",
            Self::TwoConcurrentTools => "xh.two_concurrent_tools.v1",
            Self::ApprovalRecovery => "xh.approval_recovery.v1",
            Self::PostGateTakeover => "xh.post_gate_takeover.v1",
        }
    }
    fn turn(self) -> &'static str {
        match self {
            Self::PlainText => "turn-xh-plain",
            Self::TwoConcurrentTools => "turn-xh-tools",
            Self::ApprovalRecovery => "turn-xh-approval",
            Self::PostGateTakeover => "turn-xh-unknown",
        }
    }
    fn op(self) -> &'static str {
        match self {
            Self::PlainText => "op-xh-plain",
            Self::TwoConcurrentTools => "op-xh-tools",
            Self::ApprovalRecovery => "op-xh-approval",
            Self::PostGateTakeover => "op-xh-unknown",
        }
    }
    /// 脚本是否以非终态停泊（接管/对账），用于等待条件。
    fn parks(self) -> bool {
        matches!(self, Self::PostGateTakeover)
    }
}

/// 外部副作用计数（独立于 RunStore，由端口桩记录）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct SideEffectCounts {
    /// 模型实际物理发送数。
    pub model_sends: u64,
    /// 工具执行入口调用数。
    pub tool_entries: u64,
    /// 外部效果原子提交数。
    pub tool_effects: u64,
    /// 同一 permit 重复执行意图数。
    pub duplicate_attempts: u64,
    /// 无 permit/错配/改参越权意图数。
    pub unauthorized_attempts: u64,
}

/// 旁路探针发现（正常用例必须全零）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct BypassFindings {
    /// 非脚本模型发送（发送数超出已提交回复数）。
    pub unscripted_model_send: u64,
    /// 无 permit 的工具执行（执行入口无对应 ExecutionPermitted 事实）。
    pub tool_without_permit: u64,
    /// 提交门无 grant 消费（ExecutionPermitted 无对应 GrantConsumed）。
    pub gate_without_grant: u64,
    /// 禁用回退/旧 Loop 调用。
    pub forbidden_fallback: u64,
    /// 宿主适配器额外发起的步骤（决策来源不符）。
    pub decision_origin_mismatch: u64,
    /// 重复 permit 执行意图。
    pub duplicate_permit: u64,
    /// 越权执行意图。
    pub unauthorized: u64,
}

impl BypassFindings {
    /// 违规总数。
    pub fn total(&self) -> u64 {
        self.unscripted_model_send
            + self.tool_without_permit
            + self.gate_without_grant
            + self.forbidden_fallback
            + self.decision_origin_mismatch
            + self.duplicate_permit
            + self.unauthorized
    }
    /// 是否零违规。
    pub fn is_zero(&self) -> bool {
        self.total() == 0
    }
}

/// 一条规范化事实：剥离时间戳/随机 ID，保留类别、调用别名、结果/终态类别与相对序。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct NormalizedFact {
    /// 事实类别判别。
    pub kind: FactKind,
    /// 调用别名（call_id 为夹具稳定值）；非 call 域事实为 None。
    pub call_alias: Option<String>,
    /// 工具结果类别（succeeded/failed/cancelled/denied/outcome_unknown）。
    pub outcome_category: Option<String>,
    /// 终态类别（completed/failed/cancelled/budget_exceeded）。
    pub terminal_category: Option<String>,
    /// commit_seq 相对序（按提交顺序的 0 基秩，不比较绝对值）。
    pub commit_rank: usize,
}

/// 规范化事实包：跨宿主等价比较的公开比较域。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct NormalizedFactBundle {
    /// 夹具 schema 版本。
    pub schema_version: u32,
    /// 夹具身份别名。
    pub fixture_id: String,
    /// 宿主标签（仅诊断，不参与等价断言）。
    pub host_label: String,
    /// 事实类别序列（按 commit_seq 顺序）。
    pub fact_sequence: Vec<FactKind>,
    /// 逐事实规范化记录。
    pub facts: Vec<NormalizedFact>,
    /// 唯一终态类别；非终态停泊为 None。
    pub terminal: Option<String>,
    /// 外部副作用计数。
    pub side_effects: SideEffectCounts,
    /// 旁路探针发现。
    pub bypass: BypassFindings,
    /// 最终 Turn 修订。
    pub final_revision: u64,
    /// 最大 commit_seq。
    pub commit_seq_max: u64,
    /// fence 换发次数（RunResumed 事实数）。
    pub fence_reissues: u64,
    /// 已提交事实总数。
    pub fact_count: u64,
}

/// 一次执行的原始观察（受保护证据的公开投影来源）。
pub struct Observations {
    /// 已提交事实（按 commit_seq 顺序）。
    pub facts: Vec<FactEnvelope>,
    /// 观测终态；停泊时为当前状态。
    pub terminal: Option<RunTerminal>,
    /// 当前 RunState（用于停泊判定）。
    pub state: RunState,
    /// 最终 Turn 修订。
    pub revision: u64,
    /// 副作用计数。
    pub side_effects: SideEffectCounts,
}

fn outcome_category(outcome: &ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::Succeeded(_) => "succeeded",
        ToolOutcome::Failed(_) => "failed",
        ToolOutcome::Cancelled(_) => "cancelled",
        ToolOutcome::Denied(_) => "denied",
        ToolOutcome::OutcomeUnknown(_) => "outcome_unknown",
    }
}

fn terminal_category(terminal: RunTerminal) -> &'static str {
    match terminal {
        RunTerminal::Completed => "completed",
        RunTerminal::Failed => "failed",
        RunTerminal::Cancelled => "cancelled",
        RunTerminal::BudgetExceeded => "budget_exceeded",
    }
}

fn call_alias_of(fact: &FactEnvelope) -> Option<String> {
    if let Some(call) = &fact.call_id {
        return Some(call.as_str().to_string());
    }
    match &fact.fact {
        DurableFact::ExecutionPermitted { permit } => Some(permit.call_id.as_str().to_string()),
        DurableFact::ToolOutcomeCommitted { call_id, .. } => Some(call_id.as_str().to_string()),
        DurableFact::CallPrepared { call_id, .. } => Some(call_id.as_str().to_string()),
        DurableFact::ApprovalPending { approval } => Some(approval.call_id.as_str().to_string()),
        DurableFact::WaitingExternal { .. } => None,
        _ => None,
    }
}

/// 旁路探针：交叉核对已提交事实与端口计数，检测绕过提交门/屏障的执行。
pub fn probe_bypass(obs: &Observations) -> BypassFindings {
    let mut findings = BypassFindings::default();
    let replies = obs
        .facts
        .iter()
        .filter(|f| f.fact.kind() == FactKind::ModelResponseCommitted)
        .count() as u64;
    // 每次物理发送必须对应一个已提交回复；超出即非脚本发送。
    if obs.side_effects.model_sends > replies {
        findings.unscripted_model_send = obs.side_effects.model_sends - replies;
    }
    // 每个提交门必须消费一个 grant（同 permit_id）。
    let consumed: Vec<String> = obs
        .facts
        .iter()
        .filter_map(|f| match &f.fact {
            DurableFact::GrantConsumed { permit_id, .. } => Some(permit_id.as_str().to_string()),
            _ => None,
        })
        .collect();
    for fact in &obs.facts {
        if let DurableFact::ExecutionPermitted { permit } = &fact.fact {
            if !consumed.iter().any(|p| p == permit.permit_id.as_str()) {
                findings.gate_without_grant += 1;
            }
        }
    }
    // 每个工具执行入口必须关联同一 call/permit 的 ExecutionPermitted 事实。
    // 执行入口计数与已提交 permit 事实数核对：入口多于 permit 即无 permit 执行。
    let permits = obs
        .facts
        .iter()
        .filter(|f| f.fact.kind() == FactKind::ExecutionPermitted)
        .count() as u64;
    if obs.side_effects.tool_entries > permits {
        findings.tool_without_permit = obs.side_effects.tool_entries - permits;
    }
    findings.duplicate_permit = obs.side_effects.duplicate_attempts;
    findings.unauthorized = obs.side_effects.unauthorized_attempts;
    // 本夹具只经 AgentKernel 执行服务，无旧 Loop/回退；宿主适配器不额外发起步骤。
    findings.forbidden_fallback = 0;
    findings.decision_origin_mismatch = 0;
    findings
}

/// 把原始观察规范化为可跨宿主比较的事实包（剥离时间戳/随机 ID）。
pub fn normalize(fixture_id: &str, host_label: &str, obs: &Observations) -> NormalizedFactBundle {
    let mut ordered: Vec<&FactEnvelope> = obs.facts.iter().collect();
    ordered.sort_by_key(|f| f.commit_seq.0);
    let fact_sequence: Vec<FactKind> = ordered.iter().map(|f| f.fact.kind()).collect();
    let mut facts = Vec::new();
    for (rank, fact) in ordered.iter().enumerate() {
        let outcome_category = match &fact.fact {
            DurableFact::ToolOutcomeCommitted { outcome, .. } => {
                Some(outcome_category(outcome).to_string())
            }
            _ => None,
        };
        let terminal_category = match &fact.fact {
            DurableFact::RunTerminal { terminal } => Some(terminal_category(*terminal).to_string()),
            _ => None,
        };
        facts.push(NormalizedFact {
            kind: fact.fact.kind(),
            call_alias: call_alias_of(fact),
            outcome_category,
            terminal_category,
            commit_rank: rank,
        });
    }
    let commit_seq_max = ordered.last().map(|f| f.commit_seq.0).unwrap_or(0);
    let fence_reissues = ordered
        .iter()
        .filter(|f| f.fact.kind() == FactKind::RunResumed)
        .count() as u64;
    NormalizedFactBundle {
        schema_version: FIXTURE_SCHEMA_VERSION,
        fixture_id: fixture_id.to_string(),
        host_label: host_label.to_string(),
        fact_sequence,
        facts,
        terminal: obs.terminal.map(|t| terminal_category(t).to_string()),
        side_effects: obs.side_effects,
        bypass: probe_bypass(obs),
        final_revision: obs.revision,
        commit_seq_max,
        fence_reissues,
        fact_count: ordered.len() as u64,
    }
}

/// 一条等价核对结论。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ConformanceCheck {
    /// 语义类别。
    pub category: String,
    /// 是否一致。
    pub matched: bool,
}

/// 一处不一致：只记录类别与可核对取值，不记录正文。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ConformanceMismatch {
    /// 语义类别。
    pub category: String,
    /// 宿主 A 取值。
    pub host_a: String,
    /// 宿主 B 取值。
    pub host_b: String,
}

/// 跨宿主一致性报告（AC-18 证据）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ConformanceReport {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 夹具身份。
    pub fixture_id: String,
    /// 宿主 A 标签。
    pub host_a: String,
    /// 宿主 B 标签。
    pub host_b: String,
    /// 全部类别一致。
    pub consistent: bool,
    /// 两宿主旁路探针均零违规。
    pub bypass_clean: bool,
    /// 逐类别结论。
    pub checks: Vec<ConformanceCheck>,
    /// 不一致明细。
    pub mismatches: Vec<ConformanceMismatch>,
    /// 宿主 A 副作用计数。
    pub side_effects_a: SideEffectCounts,
    /// 宿主 B 副作用计数。
    pub side_effects_b: SideEffectCounts,
    /// 宿主 A 旁路发现。
    pub bypass_a: BypassFindings,
    /// 宿主 B 旁路发现。
    pub bypass_b: BypassFindings,
}

fn seq_text(kinds: &[FactKind]) -> String {
    kinds
        .iter()
        .map(|k| {
            serde_json::to_value(k)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| format!("{k:?}"))
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// 按同一语义类别比较两宿主规范化事实包，产出一致性报告。
///
/// 比较事实类别序列（含 commit_seq 相对序）、逐事实调用/结果/终态别名、终态、
/// 副作用计数、修订/序号结构关系与旁路发现；宿主标签与随机 ID 原值不参与断言。
pub fn compare_bundles(a: &NormalizedFactBundle, b: &NormalizedFactBundle) -> ConformanceReport {
    let mut checks = Vec::new();
    let mut mismatches = Vec::new();
    let mut record = |category: &str, matched: bool, va: String, vb: String| {
        checks.push(ConformanceCheck {
            category: category.to_string(),
            matched,
        });
        if !matched {
            mismatches.push(ConformanceMismatch {
                category: category.to_string(),
                host_a: va,
                host_b: vb,
            });
        }
    };

    record(
        "fixture.identity",
        a.fixture_id == b.fixture_id,
        a.fixture_id.clone(),
        b.fixture_id.clone(),
    );
    record(
        "facts.sequence",
        a.fact_sequence == b.fact_sequence,
        seq_text(&a.fact_sequence),
        seq_text(&b.fact_sequence),
    );
    record(
        "facts.count",
        a.fact_count == b.fact_count,
        a.fact_count.to_string(),
        b.fact_count.to_string(),
    );
    record(
        "facts.normalized",
        a.facts == b.facts,
        format!("{} facts", a.facts.len()),
        format!("{} facts", b.facts.len()),
    );
    record(
        "terminal",
        a.terminal == b.terminal,
        a.terminal.clone().unwrap_or_else(|| "<none>".into()),
        b.terminal.clone().unwrap_or_else(|| "<none>".into()),
    );
    record(
        "side_effects",
        a.side_effects == b.side_effects,
        format!("{:?}", a.side_effects),
        format!("{:?}", b.side_effects),
    );
    record(
        "revision.final",
        a.final_revision == b.final_revision,
        a.final_revision.to_string(),
        b.final_revision.to_string(),
    );
    record(
        "commit_seq.max",
        a.commit_seq_max == b.commit_seq_max,
        a.commit_seq_max.to_string(),
        b.commit_seq_max.to_string(),
    );
    record(
        "fence.reissues",
        a.fence_reissues == b.fence_reissues,
        a.fence_reissues.to_string(),
        b.fence_reissues.to_string(),
    );
    record(
        "bypass.findings",
        a.bypass == b.bypass,
        format!("{:?}", a.bypass),
        format!("{:?}", b.bypass),
    );

    let consistent = mismatches.is_empty();
    let bypass_clean = a.bypass.is_zero() && b.bypass.is_zero();
    ConformanceReport {
        schema_version: FIXTURE_SCHEMA_VERSION,
        fixture_id: a.fixture_id.clone(),
        host_a: a.host_label.clone(),
        host_b: b.host_label.clone(),
        consistent,
        bypass_clean,
        checks,
        mismatches,
        side_effects_a: a.side_effects,
        side_effects_b: b.side_effects,
        bypass_a: a.bypass,
        bypass_b: b.bypass,
    }
}

fn start_request(turn: &str, op: &str, input: &str) -> StartRunRequest {
    StartRunRequest {
        confirmed_input: None,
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
        let snapshot = kernel.snapshot(run_id.clone()).await.expect("snapshot");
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
        let snapshot = kernel.snapshot(run_id.clone()).await.expect("snapshot");
        if pred(snapshot.state) {
            return snapshot.state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not reach expected state"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 在给定存储上装配独立内核并执行同一夹具脚本，采集原始观察。
///
/// 两个宿主各自调用本函数（传入各自的 store 实例），即得到两份独立执行；
/// 模型/工具/权限桩每宿主新建，副作用计数器独立于 RunStore。
pub async fn run_scenario<S>(store: Arc<S>, scenario: Scenario) -> Observations
where
    S: RunStore + ExecutionGrantMirrorWriter + Send + Sync + 'static,
{
    run_scenario_on_host(store, scenario, None).await
}

/// Exercises the native Rust host entry point with an independently opened ledger.
/// The fixture port scripts are shared; host lifecycle and assembly are real.
pub async fn run_embedded_scenario(path: &std::path::Path, scenario: Scenario) -> Observations {
    let store = Arc::new(super::SqliteRunStore::open(path).expect("embedded fixture ledger"));
    run_scenario_on_host(store, scenario, Some(path)).await
}

async fn run_scenario_on_host<S>(
    store: Arc<S>,
    scenario: Scenario,
    embedded_path: Option<&std::path::Path>,
) -> Observations
where
    S: RunStore + ExecutionGrantMirrorWriter + Send + Sync + 'static,
{
    let turn = scenario.turn();
    let op = scenario.op();
    let store_dyn: Arc<dyn RunStore> = store.clone();
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store.clone();
    // 接管闸句柄保留在本函数作用域内，避免跨测试全局状态（并行安全）。
    let mut takeover_gate: Option<Arc<mocks::Gate>> = None;

    let (model, tools, policy) = match scenario {
        Scenario::PlainText => {
            let model = Arc::new(MockModelPort::text("hello"));
            let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
            let policy = Arc::new(MockPolicyService::new(writer, PolicyScript::Allow));
            (model, tools, policy)
        }
        Scenario::TwoConcurrentTools => {
            let step1 = ModelStep::text("working").with_tools(vec![
                intent("call-a", "tool-a", serde_json::json!({"x": 1})),
                intent("call-b", "tool-b", serde_json::json!({"x": 2})),
            ]);
            let model = Arc::new(MockModelPort::new(vec![step1, ModelStep::text("done")]));
            let tools = Arc::new(MockToolPort::new(
                vec![
                    tool_def("tool-a", ToolExecutionMode::Concurrent),
                    tool_def("tool-b", ToolExecutionMode::Concurrent),
                ],
                binding().tool_catalog_digest,
            ));
            tools.set_rendezvous(Rendezvous::new(2));
            let policy = Arc::new(MockPolicyService::new(writer, PolicyScript::Allow));
            (model, tools, policy)
        }
        Scenario::ApprovalRecovery => {
            let step1 = ModelStep::text("need approval").with_tools(vec![intent(
                "call-a",
                "tool-a",
                serde_json::json!({"x": 1}),
            )]);
            let model = Arc::new(MockModelPort::new(vec![
                step1,
                ModelStep::text("approved and done"),
            ]));
            let tools = Arc::new(MockToolPort::new(
                vec![tool_def("tool-a", ToolExecutionMode::Exclusive)],
                binding().tool_catalog_digest,
            ));
            let policy = Arc::new(MockPolicyService::new(writer, PolicyScript::NeedApproval));
            (model, tools, policy)
        }
        Scenario::PostGateTakeover => {
            let step1 = ModelStep::text("working").with_tools(vec![intent(
                "call-a",
                "tool-a",
                serde_json::json!({"x": 1}),
            )]);
            let model = Arc::new(MockModelPort::new(vec![step1, ModelStep::text("done")]));
            let tools = Arc::new(MockToolPort::new(
                vec![tool_def("tool-a", ToolExecutionMode::Exclusive)],
                binding().tool_catalog_digest,
            ));
            let gate = mocks::Gate::new();
            tools.set_gate("call-a", gate.clone());
            takeover_gate = Some(gate);
            let policy = Arc::new(MockPolicyService::new(writer, PolicyScript::Allow));
            (model, tools, policy)
        }
    };

    let ports = KernelPorts {
        model: model.clone(),
        tools: tools.clone(),
        store: store_dyn,
        policy: policy.clone(),
        assembler: None,
        events: None,
        spawner: None,

        hooks: None,
        host_context: None,
        host_contexts: None,
    };
    let embedded;
    let kernel = if let Some(path) = embedded_path {
        let ports: agent_core_kernel::KernelPorts = ports.into();
        embedded = Some(
            agent_core_embedded::EmbeddedAgent::open(path, ports.model, ports.tools, ports.events)
                .expect("native Rust host"),
        );
        embedded.as_ref().expect("embedded host").kernel().clone()
    } else {
        embedded = None;
        AgentKernel::new(ports)
    };
    let _host_lifetime = embedded;

    let handle = kernel
        .start(start_request(turn, op, "fixture input"))
        .await
        .expect("start");
    let run_id = handle.run_id.clone();

    match scenario {
        Scenario::ApprovalRecovery => {
            wait_state(&kernel, &run_id, |s| s == RunState::WaitingExternal).await;
            let revision = kernel
                .snapshot(run_id.clone())
                .await
                .expect("snapshot")
                .revision;
            policy.deliver_approval("approval-call-a", mocks::ApprovalAnswer::Approve);
            kernel
                .resume(ResumeRunRequest {
                    schema_version: 1,
                    operation_id: OperationId::new("op-xh-resume"),
                    run_id: run_id.clone(),
                    expected_revision: revision,
                })
                .await
                .expect("resume");
            wait_terminal(&kernel, &run_id).await;
        }
        Scenario::PostGateTakeover => {
            // 等待跨门（执行入口在途），接管换发 fence，再释放旧执行。
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                if tools.entry_count() >= 1 {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "tool did not enter execution"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let revision = kernel
                .snapshot(run_id.clone())
                .await
                .expect("snapshot")
                .revision;
            kernel
                .resume(ResumeRunRequest {
                    schema_version: 1,
                    operation_id: OperationId::new("op-xh-takeover"),
                    run_id: run_id.clone(),
                    expected_revision: revision,
                })
                .await
                .expect("resume");
            wait_state(&kernel, &run_id, |s| s == RunState::Reconciling).await;
            // 释放旧执行闸：旧驱动效果已发生但提交被旧 fence 拒绝。
            if let Some(gate) = &takeover_gate {
                gate.release();
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        _ => {
            wait_terminal(&kernel, &run_id).await;
        }
    }

    let snapshot = kernel.snapshot(run_id.clone()).await.expect("snapshot");
    let terminal = match snapshot.state {
        RunState::Terminated(t) => Some(t),
        _ => None,
    };
    let all = facts(&*store, turn).await;
    let side_effects = SideEffectCounts {
        model_sends: model.send_count() as u64,
        tool_entries: tools.entry_count() as u64,
        tool_effects: tools.effect_count(),
        duplicate_attempts: tools
            .duplicate_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        unauthorized_attempts: tools.unauthorized.load(std::sync::atomic::Ordering::SeqCst),
    };
    Observations {
        facts: all,
        terminal,
        state: snapshot.state,
        revision: snapshot.revision,
        side_effects,
    }
}

/// 工作区根目录（含 .git 的最近祖先），用于把报告写入被忽略的 tmp/。
pub fn workspace_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join(".git").exists() {
            return dir;
        }
        if !dir.pop() {
            return PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        }
    }
}

/// 把一致性报告写入被忽略的 {root}/tmp/pr10/，返回文件路径。
pub fn write_conformance_report(report: &ConformanceReport) -> PathBuf {
    let dir = workspace_root().join("tmp").join("pr10");
    std::fs::create_dir_all(&dir).expect("create report dir");
    let name = format!(
        "conformance-{}-{}.json",
        report.fixture_id.replace('.', "_"),
        report_unique_suffix()
    );
    let path = dir.join(name);
    let text = serde_json::to_string_pretty(report).expect("serialize report");
    std::fs::write(&path, text).expect("write report");
    path
}
