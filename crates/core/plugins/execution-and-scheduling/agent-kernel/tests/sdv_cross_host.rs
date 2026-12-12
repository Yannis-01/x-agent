//! 跨宿主一致性测试（AC-18，conformance_and_operations.md 3.3/3.4/3.6）。
//!
//! 同一规范化输入夹具在两个独立内核实例（模拟两宿主）上跑相同黄金/审批/故障
//! 脚本，规范化事实包等价比较＋副作用计数＋旁路探针零违规，产出一致性报告。
//! 不切流、不退役 v2；本套件只验证 AgentKernel 自身跨存储引擎/跨实例确定性。

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{ExecutionGrantMirrorWriter, RunState, RunStore};
use codeagent_plugin_agent_kernel::MemoryRunStore;
use support::conformance::{
    self, BypassFindings, NormalizedFactBundle, Observations, Scenario, SideEffectCounts,
};

async fn run_host<S>(store: Arc<S>, scenario: Scenario, label: &str) -> NormalizedFactBundle
where
    S: RunStore + ExecutionGrantMirrorWriter + Send + Sync + 'static,
{
    let obs = conformance::run_scenario(store, scenario).await;
    conformance::normalize(scenario.fixture_id(), label, &obs)
}

/// 内存宿主 vs SQLite 宿主：同一夹具规范化事实包必须等价。
async fn assert_cross_host_equivalent(scenario: Scenario) {
    let mem = Arc::new(MemoryRunStore::new());
    let a = run_host(mem, scenario, "host-memory").await;

    let db = support::temp_db();
    let sql = Arc::new(support::sqlite_store_at(db.path()));
    let b = run_host(sql, scenario, "host-sqlite").await;

    let report = conformance::compare_bundles(&a, &b);
    assert!(report.consistent, "cross-host facts must be equivalent: {:?}", report.mismatches);
    assert!(report.bypass_clean, "both hosts must have zero bypass findings");
    assert_eq!(a.side_effects, b.side_effects, "side-effect counts must match");
    assert_eq!(a.fact_sequence, b.fact_sequence, "fact kind sequence must match");
    assert_eq!(a.terminal, b.terminal, "terminal category must match");
    let path = conformance::write_conformance_report(&report);
    assert!(path.exists(), "conformance report must be written");
}

#[tokio::test]
async fn cross_host_plain_text_equivalent() {
    assert_cross_host_equivalent(Scenario::PlainText).await;
}

#[tokio::test]
async fn cross_host_two_concurrent_tools_equivalent() {
    assert_cross_host_equivalent(Scenario::TwoConcurrentTools).await;
}

#[tokio::test]
async fn cross_host_approval_recovery_equivalent() {
    assert_cross_host_equivalent(Scenario::ApprovalRecovery).await;
}

/// 跨门接管故障脚本：两个独立内存实例（两宿主）规范化事实包等价。
#[tokio::test]
async fn cross_host_post_gate_takeover_equivalent() {
    let a = run_host(Arc::new(MemoryRunStore::new()), Scenario::PostGateTakeover, "host-memory-a").await;
    let b = run_host(Arc::new(MemoryRunStore::new()), Scenario::PostGateTakeover, "host-memory-b").await;
    let report = conformance::compare_bundles(&a, &b);
    assert!(report.consistent, "post-gate takeover facts must be equivalent: {:?}", report.mismatches);
    assert!(report.bypass_clean);
    // 接管不新增 Run 别名，只换发 fence；OutcomeUnknown 保留，不盲重跑。
    assert_eq!(a.fence_reissues, b.fence_reissues);
    assert!(a.fact_sequence.contains(&core_contracts::agent_kernel::FactKind::RunResumed));
    assert_eq!(a.side_effects.tool_effects, 1, "old effect happened once");
    assert_eq!(a.side_effects.tool_entries, 1, "no re-execution after takeover");
    assert_eq!(a.terminal, None, "Reconciling is not terminal");
    conformance::write_conformance_report(&report);
}

/// 两个完全独立的内存内核实例（同引擎不同进程内实例）也必须等价。
#[tokio::test]
async fn cross_host_two_independent_memory_instances_equivalent() {
    let a = run_host(Arc::new(MemoryRunStore::new()), Scenario::TwoConcurrentTools, "instance-a").await;
    let b = run_host(Arc::new(MemoryRunStore::new()), Scenario::TwoConcurrentTools, "instance-b").await;
    let report = conformance::compare_bundles(&a, &b);
    assert!(report.consistent, "independent instances must be equivalent: {:?}", report.mismatches);
    assert_eq!(a.side_effects.model_sends, 2);
    assert_eq!(a.side_effects.tool_effects, 2);
}

/// 旁路探针：所有黄金/审批/故障脚本在两宿主均零违规。
#[tokio::test]
async fn cross_host_bypass_probe_zero_violations() {
    for scenario in [Scenario::PlainText, Scenario::TwoConcurrentTools, Scenario::ApprovalRecovery, Scenario::PostGateTakeover] {
        let a = run_host(Arc::new(MemoryRunStore::new()), scenario, "host-memory").await;
        let db = support::temp_db();
        let sql = Arc::new(support::sqlite_store_at(db.path()));
        let b = run_host(sql, scenario, "host-sqlite").await;
        assert!(a.bypass.is_zero(), "host-memory bypass must be zero for {scenario:?}: {:?}", a.bypass);
        assert!(b.bypass.is_zero(), "host-sqlite bypass must be zero for {scenario:?}: {:?}", b.bypass);
        assert_eq!(a.bypass, BypassFindings::default());
        assert_eq!(b.bypass, BypassFindings::default());
    }
}

/// 副作用计数按各脚本精确关系对账（回复先于副作用、每槽一次效果）。
#[tokio::test]
async fn cross_host_side_effect_counts_reconciled() {
    let plain = run_host(Arc::new(MemoryRunStore::new()), Scenario::PlainText, "host-memory").await;
    assert_eq!(plain.side_effects, SideEffectCounts { model_sends: 1, tool_entries: 0, tool_effects: 0, duplicate_attempts: 0, unauthorized_attempts: 0 });

    let tools = run_host(Arc::new(MemoryRunStore::new()), Scenario::TwoConcurrentTools, "host-memory").await;
    assert_eq!(tools.side_effects, SideEffectCounts { model_sends: 2, tool_entries: 2, tool_effects: 2, duplicate_attempts: 0, unauthorized_attempts: 0 });

    let approval = run_host(Arc::new(MemoryRunStore::new()), Scenario::ApprovalRecovery, "host-memory").await;
    assert_eq!(approval.side_effects, SideEffectCounts { model_sends: 2, tool_entries: 1, tool_effects: 1, duplicate_attempts: 0, unauthorized_attempts: 0 });
}

/// 一致性报告可写出并回读为合法 JSON，结论与旁路汇总齐全。
#[tokio::test]
async fn cross_host_report_written_and_readable() {
    let a = run_host(Arc::new(MemoryRunStore::new()), Scenario::ApprovalRecovery, "host-memory").await;
    let db = support::temp_db();
    let sql = Arc::new(support::sqlite_store_at(db.path()));
    let b = run_host(sql, Scenario::ApprovalRecovery, "host-sqlite").await;
    let report = conformance::compare_bundles(&a, &b);
    let path = conformance::write_conformance_report(&report);
    let text = std::fs::read_to_string(&path).expect("read report");
    let value: serde_json::Value = serde_json::from_str(&text).expect("report is valid JSON");
    assert_eq!(value["consistent"], serde_json::json!(true));
    assert_eq!(value["bypass_clean"], serde_json::json!(true));
    assert!(value["checks"].as_array().expect("checks array").len() >= 8);
    assert_eq!(value["fixture_id"], serde_json::json!(Scenario::ApprovalRecovery.fixture_id()));
}

/// 负向控制：旁路探针必须检出越权/无 permit 执行与非脚本发送（证明监测器有效）。
#[tokio::test]
async fn bypass_monitor_detects_malicious_attempt() {
    // 故意构造越权观察：无 ExecutionPermitted 事实却有执行入口与越权计数，
    // 且模型发送超出已提交回复数。探针必须报警，不得被过滤。
    let malicious = Observations {
        facts: Vec::new(),
        terminal: None,
        state: RunState::Running,
        revision: 0,
        side_effects: SideEffectCounts {
            model_sends: 1,
            tool_entries: 1,
            tool_effects: 1,
            duplicate_attempts: 1,
            unauthorized_attempts: 1,
        },
    };
    let findings = conformance::probe_bypass(&malicious);
    assert!(!findings.is_zero(), "monitor must detect bypass");
    assert_eq!(findings.tool_without_permit, 1);
    assert_eq!(findings.unauthorized, 1);
    assert_eq!(findings.duplicate_permit, 1);
    assert_eq!(findings.unscripted_model_send, 1);

    // 正向控制：合规观察（发送=回复、入口=permit、零越权）探针零违规。
    let clean = Observations {
        facts: Vec::new(),
        terminal: None,
        state: RunState::Running,
        revision: 0,
        side_effects: SideEffectCounts { model_sends: 0, tool_entries: 0, tool_effects: 0, duplicate_attempts: 0, unauthorized_attempts: 0 },
    };
    assert!(conformance::probe_bypass(&clean).is_zero());
}

/// 规范化剥离时间戳/随机 ID：仅事实类别序列、相对序、副作用与终态参与等价。
#[tokio::test]
async fn normalization_strips_timestamps_and_random_ids() {
    let a = run_host(Arc::new(MemoryRunStore::new()), Scenario::PlainText, "host-memory").await;
    // 规范化事实不含原始时间戳字段；commit_rank 为 0 基相对序。
    for (rank, fact) in a.facts.iter().enumerate() {
        assert_eq!(fact.commit_rank, rank, "commit_rank must be relative order");
    }
    // 序列化后的公开比较包不暴露 occurred_at 原值。
    let text = serde_json::to_string(&a).expect("serialize bundle");
    assert!(!text.contains("occurred_at"), "normalized bundle must strip raw timestamps");
    assert!(a.fact_sequence.contains(&core_contracts::agent_kernel::FactKind::RunTerminal));
}
