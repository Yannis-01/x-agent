//! 性能测量框架测试（conformance_and_operations.md 6.2/7.4，ports.md 7）。
//!
//! 基准测量黄金两轮/审批恢复/持久化提交的事实提交时延与吞吐，验证增量不写
//! RunStore、有界扫描背压，产出 P50/P95/P99 原始样本＋分位算法报告。不设任何
//! 未经测量的阈值；正确性 oracle 先于性能分布。报告写入被忽略的 tmp/pr10/。

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    AgentRuntime, ExecutionGrantMirrorWriter, HistoryQuery, LoopFactory, RunState, RunStore,
    StartRunRequest,
};
use codeagent_plugin_agent_kernel::{AgentKernel, KernelPorts, MemoryRunStore};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{DurableFact, FactKind, KernelErrorCode, OperationId, RunId};
use support::conformance::{self, Scenario};
use support::mocks::{MockModelPort, MockPolicyService, MockToolPort, ModelStep, PolicyScript};
use support::perf::{
    self, Environment, PerfCheck, PerfReport, QUANTILE_ALGORITHM, SampleSet, Timer, TimingStore,
    WorkloadReport,
};
use support::{binding, facts};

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
        let snapshot = kernel.snapshot(run_id.clone()).await.expect("snapshot");
        if matches!(snapshot.state, RunState::Terminated(_)) {
            return snapshot.state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not terminate"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 在计时存储上执行同一夹具脚本，产出事实提交时延/吞吐工作负载报告。
async fn measure_on<S>(
    store: Arc<S>,
    scenario: Scenario,
    name: &str,
    description: &str,
) -> WorkloadReport
where
    S: RunStore + ExecutionGrantMirrorWriter + Send + Sync + 'static,
{
    let timing = Arc::new(TimingStore::new(store));
    let wall = Timer::start();
    let obs = conformance::run_scenario(timing.clone(), scenario).await;
    let wall_nanos = wall.elapsed_nanos();
    let samples = timing.commit_samples();
    let mut set = SampleSet::new(name);
    for s in &samples {
        set.record(*s);
    }
    let total_facts = timing.fact_count();
    let commit_count = timing.commit_count();
    let throughput = if wall_nanos > 0 {
        total_facts as f64 / (wall_nanos as f64 / 1e9)
    } else {
        0.0
    };
    let bypass = conformance::probe_bypass(&obs);
    let checks = vec![
        PerfCheck {
            category: "correctness.bypass_zero".to_string(),
            passed: bypass.is_zero(),
            detail: format!("bypass_total={}", bypass.total()),
        },
        PerfCheck {
            category: "correctness.facts_committed".to_string(),
            passed: total_facts > 0 && commit_count > 0,
            detail: format!("facts={total_facts} commits={commit_count}"),
        },
    ];
    WorkloadReport {
        name: name.to_string(),
        description: description.to_string(),
        commit_latency: set.summarize(),
        throughput_facts_per_sec: throughput,
        total_facts,
        commit_count,
        wall_nanos,
        checks,
        raw_commit_samples: samples,
    }
}

/// 增量不写 RunStore：流式增量数变化不得改变提交批次/事实数。
async fn streaming_commit_counts(deltas: usize) -> (u64, u64, Vec<u64>) {
    let timing = Arc::new(TimingStore::new(Arc::new(MemoryRunStore::new())));
    let mut step = ModelStep::text("hello");
    step.deltas = (0..deltas).map(|i| format!("chunk-{i}")).collect();
    let model = Arc::new(MockModelPort::new(vec![step]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(timing.clone(), PolicyScript::Allow));
    let kernel = AgentKernel::new(KernelPorts {
        model,
        tools,
        store: timing.clone(),
        policy,
        assembler: None,
        events: None,
        spawner: None,

        hooks: None,
        host_context: None,
        host_contexts: None,
    });
    let handle = kernel
        .start(start_request("turn-perf-stream", "op-perf-stream", "hi"))
        .await
        .expect("start");
    wait_terminal(&kernel, &handle.run_id).await;
    (
        timing.commit_count(),
        timing.fact_count(),
        timing.commit_samples(),
    )
}

// covers: AK-F-005
#[tokio::test]
async fn incremental_deltas_do_not_write_runstore() {
    let (base_commits, base_facts, _) = streaming_commit_counts(0).await;
    let (stream_commits, stream_facts, samples) = streaming_commit_counts(64).await;
    assert_eq!(
        base_commits, stream_commits,
        "64 ephemeral deltas must not add RunStore commit batches"
    );
    assert_eq!(
        base_facts, stream_facts,
        "deltas must not add durable facts"
    );
    assert!(
        !samples.is_empty(),
        "commit latency samples must be collected"
    );
    // 完整回复才形成事务：唯一 ModelResponseCommitted。
    let store = Arc::new(MemoryRunStore::new());
    let timing = Arc::new(TimingStore::new(store.clone()));
    let mut step = ModelStep::text("hello");
    step.deltas = (0..32).map(|i| format!("d{i}")).collect();
    let model = Arc::new(MockModelPort::new(vec![step]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(timing.clone(), PolicyScript::Allow));
    let kernel = AgentKernel::new(KernelPorts {
        model,
        tools,
        store: timing.clone(),
        policy,
        assembler: None,
        events: None,
        spawner: None,
        hooks: None,
        host_context: None,
        host_contexts: None,
    });
    let handle = kernel
        .start(start_request("turn-perf-stream2", "op-perf-stream2", "hi"))
        .await
        .expect("start");
    wait_terminal(&kernel, &handle.run_id).await;
    let all = facts(&*store, "turn-perf-stream2").await;
    assert_eq!(
        all.iter()
            .filter(|f| f.fact.kind() == FactKind::ModelResponseCommitted)
            .count(),
        1
    );
}

/// 有界扫描背压：分页有界、背压排空、零/非法 limit 拒绝。
// covers: AK-F-014
#[tokio::test]
async fn bounded_scan_backpressure_paginates_and_rejects_invalid() {
    let store = Arc::new(MemoryRunStore::new());
    let lease = support::admit(&*store, "turn-perf-bp", "run-perf-bp", "op-admit").await;
    let fence = lease.fencing_token.0;
    let rev = lease.handle.accepted_revision;
    let batch: Vec<_> = (0..12)
        .map(|i| {
            support::new_fact(
                &format!("bp-fact-{i}"),
                DurableFact::CancelRequested {
                    operation_id: OperationId::new(format!("op-bp-{i}")),
                    reason: "backpressure-probe".to_string(),
                },
            )
        })
        .collect();
    store
        .commit(support::commit_request(
            "turn-perf-bp",
            "run-perf-bp",
            "op-bp-batch",
            fence,
            rev,
            batch,
        ))
        .await
        .expect("commit");
    let total = facts(&*store, "turn-perf-bp").await.len();

    let mut set = SampleSet::new("bounded_history_scan");
    let mut after = None;
    let mut scanned = 0usize;
    let mut pages = 0usize;
    loop {
        let timer = Timer::start();
        let page = store
            .history(HistoryQuery {
                turn_id: TurnId::new("turn-perf-bp"),
                run_id: None,
                after_commit_seq: after,
                limit: 2,
            })
            .await
            .expect("history page");
        set.record(timer.elapsed_nanos());
        assert!(page.facts.len() <= 2, "page must be bounded by limit");
        scanned += page.facts.len();
        pages += 1;
        match page.next {
            Some(seq) => after = Some(seq),
            None => break,
        }
        assert!(pages <= total + 1, "scan must terminate");
    }
    assert_eq!(scanned, total, "bounded scan must drain the whole backlog");
    assert!(pages >= 6, "12+ facts with limit 2 must paginate");
    assert!(set.samples.len() >= 6);

    // 零 limit 拒绝（有界，不无限）。
    let err = store
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-perf-bp"),
            run_id: None,
            after_commit_seq: None,
            limit: 0,
        })
        .await
        .expect_err("zero limit rejected");
    assert_eq!(err.code, KernelErrorCode::InvalidInput);
}

/// 分位算法正确性：已知样本的 P50/P95/P99（线性插值与最近秩）。
// covers: AK-F-017
#[test]
fn quantile_algorithm_correctness() {
    let samples: Vec<u64> = (1..=100).collect();
    // 线性插值 type7：h=(n-1)*p/100。
    let p50 = perf::quantile_linear(&samples, 50.0).expect("p50");
    let p95 = perf::quantile_linear(&samples, 95.0).expect("p95");
    let p99 = perf::quantile_linear(&samples, 99.0).expect("p99");
    assert!((p50 - 50.5).abs() < 1e-9, "p50={p50}");
    assert!((p95 - 95.05).abs() < 1e-9, "p95={p95}");
    assert!((p99 - 99.01).abs() < 1e-9, "p99={p99}");
    // 最近秩：ceil(p/100*n)。
    assert_eq!(perf::quantile_nearest_rank(&samples, 50.0), Some(50));
    assert_eq!(perf::quantile_nearest_rank(&samples, 95.0), Some(95));
    assert_eq!(perf::quantile_nearest_rank(&samples, 99.0), Some(99));
    // 单调性：P50 <= P95 <= P99。
    assert!(p50 <= p95 && p95 <= p99);
    // 空样本与单样本边界。
    assert_eq!(perf::quantile_linear(&[], 50.0), None);
    assert_eq!(perf::quantile_linear(&[7], 99.0), Some(7.0));
    assert_eq!(perf::quantile_nearest_rank(&[], 50.0), None);
}

/// 性能框架可运行：跑全部工作负载，产出含原始样本与分位算法的报告并回读。
// covers: AK-F-017
#[tokio::test]
async fn perf_framework_produces_report() {
    let mut workloads = Vec::new();
    workloads.push(
        measure_on(
            Arc::new(MemoryRunStore::new()),
            Scenario::TwoConcurrentTools,
            "golden_two_round",
            "纯文本＋两个并发计数工具；输入1条；调用2；历史0",
        )
        .await,
    );
    workloads.push(
        measure_on(
            Arc::new(MemoryRunStore::new()),
            Scenario::ApprovalRecovery,
            "approval_recovery",
            "NeedApproval→答复→接管恢复→收尾；调用1；fence换发1",
        )
        .await,
    );

    let db = support::temp_db();
    let sql = Arc::new(support::sqlite_store_at(db.path()));
    workloads.push(
        measure_on(
            sql,
            Scenario::PlainText,
            "durable_commit",
            "SQLite 持久化提交（BEGIN IMMEDIATE＋FULL synchronous）；纯文本单轮",
        )
        .await,
    );

    // 增量不写验证作为工作负载报告。
    let (commits0, facts0, _) = streaming_commit_counts(0).await;
    let (commits64, facts64, stream_samples) = streaming_commit_counts(64).await;
    let mut stream_set = SampleSet::new("incremental_no_write");
    for s in &stream_samples {
        stream_set.record(*s);
    }
    workloads.push(WorkloadReport {
        name: "incremental_no_write".to_string(),
        description: "流式64增量 vs 0增量；提交批次/事实数必须相同".to_string(),
        commit_latency: stream_set.summarize(),
        throughput_facts_per_sec: 0.0,
        total_facts: facts64,
        commit_count: commits64,
        wall_nanos: 0,
        checks: vec![PerfCheck {
            category: "correctness.deltas_no_commit".to_string(),
            passed: commits0 == commits64 && facts0 == facts64,
            detail: format!(
                "commits0={commits0} commits64={commits64} facts0={facts0} facts64={facts64}"
            ),
        }],
        raw_commit_samples: stream_samples,
    });

    let report = PerfReport {
        schema_version: 1,
        environment: Environment::capture(),
        quantile_algorithm: QUANTILE_ALGORITHM.to_string(),
        workloads,
        notes: vec![
            "不设任何未经测量的性能阈值；服务目标须另行评审并有实测依据。".to_string(),
            "正确性 oracle（旁路零违规、事实提交）先于性能分布；缺陷样本不得为性能剔除。"
                .to_string(),
            "有界准入/资源队列为待冻结目标配置；本框架以有界扫描分页代表有界背压。".to_string(),
            "原始样本全部保留；分位算法 type7 线性插值＋最近秩并列报告。".to_string(),
        ],
    };

    // 框架自检：每个工作负载有原始样本，分位单调，正确性前置通过。
    for w in &report.workloads {
        assert!(
            !w.raw_commit_samples.is_empty(),
            "workload {} must collect raw samples",
            w.name
        );
        let s = &w.commit_latency;
        assert!(s.count > 0);
        if let (Some(p50), Some(p95), Some(p99)) = (s.p50, s.p95, s.p99) {
            assert!(
                p50 <= p95 && p95 <= p99,
                "quantiles must be monotonic for {}",
                w.name
            );
        }
        for c in &w.checks {
            assert!(
                c.passed,
                "correctness precondition failed for {}: {}",
                w.name, c.detail
            );
        }
    }

    let path = perf::write_perf_report(&report);
    assert!(path.exists(), "performance report must be written");
    let text = std::fs::read_to_string(&path).expect("read perf report");
    let value: serde_json::Value = serde_json::from_str(&text).expect("perf report valid JSON");
    assert!(value["workloads"].as_array().expect("workloads").len() >= 4);
    assert!(
        value["quantile_algorithm"]
            .as_str()
            .expect("algorithm")
            .contains("type7")
    );
    assert!(value["environment"]["os"].as_str().is_some());
}

/// 黄金两轮事实提交时延样本可采集且分位可计算。
// covers: AK-F-017
#[tokio::test]
async fn golden_two_round_commit_latency_samples() {
    let w = measure_on(
        Arc::new(MemoryRunStore::new()),
        Scenario::TwoConcurrentTools,
        "golden_two_round",
        "两个并发计数工具",
    )
    .await;
    assert!(
        w.commit_count >= 4,
        "two-round tool flow commits multiple batches"
    );
    assert!(w.total_facts >= 6);
    assert!(w.commit_latency.count >= 4);
    assert!(w.commit_latency.p50.is_some());
    assert!(w.throughput_facts_per_sec > 0.0);
}

/// 审批恢复事实提交时延样本可采集。
// covers: AK-F-017
#[tokio::test]
async fn approval_recovery_commit_latency_samples() {
    let w = measure_on(
        Arc::new(MemoryRunStore::new()),
        Scenario::ApprovalRecovery,
        "approval_recovery",
        "审批恢复",
    )
    .await;
    assert!(w.commit_count >= 4);
    assert!(w.commit_latency.count >= 4);
    assert!(w.commit_latency.p95.is_some());
}

/// 持久化提交时延样本可采集（SQLite 引擎）。
// covers: AK-F-017
#[tokio::test]
async fn durable_commit_latency_samples() {
    let db = support::temp_db();
    let sql = Arc::new(support::sqlite_store_at(db.path()));
    let w = measure_on(sql, Scenario::PlainText, "durable_commit", "SQLite 持久化").await;
    assert!(w.commit_count >= 1);
    assert!(w.commit_latency.count >= 1);
    assert!(w.commit_latency.p99.is_some());
}
