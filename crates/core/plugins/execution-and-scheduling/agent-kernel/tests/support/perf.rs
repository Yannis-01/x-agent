//! 性能测量框架（conformance_and_operations.md 6.2/7.4，ports.md 7）。
//!
//! 单调时钟原始采样＋分位计算（P50/P95/P99），保存全部原始样本与分位算法说明；
//! 不设任何未经测量的阈值。计时/计数 RunStore 包装测量事实提交时延与吞吐，并
//! 验证增量不写 RunStore。报告只写入被忽略的 {root}/tmp/pr10/。本模块是验证
//! 设施，不进入生产依赖图。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_runtime_contracts::agent_kernel::{
    AdmitRun, ExecutionGrantMirrorWriter, GrantMirrorReceipt, GrantMirrorWrite, HistoryPage,
    HistoryQuery, LoadRun, PublishBatch, PublishScan, RecoveryBatch, RecoveryScan, ResumeRun,
    RunLease, RunSnapshot, RunStore,
};
use core_contracts::agent_kernel::{
    BarrierReceipt, BarrierRequest, CommitFacts, CommitReceipt, ExecutionPermit, KernelError,
    OpenExecutionGate,
};
use futures_util::future::BoxFuture;
use serde::Serialize;

/// 分位算法标识：线性插值（R type 7／numpy 默认）。
pub const QUANTILE_ALGORITHM: &str = "linear_interpolation_type7: h=(n-1)*p/100; floor/ceil 相邻有序样本线性插值; 单位纳秒; 单调时钟 Instant";

/// 线性插值分位（R type 7）。输入必须已升序排序；空样本返回 None。
///
/// h = (n-1) * p/100；result = x[floor(h)] + (h-floor(h)) * (x[ceil(h)]-x[floor(h)])。
pub fn quantile_linear(sorted: &[u64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let n = sorted.len();
    if n == 1 {
        return Some(sorted[0] as f64);
    }
    let h = (n as f64 - 1.0) * (p / 100.0);
    let lo = h.floor() as usize;
    let hi = h.ceil() as usize;
    let lo = lo.min(n - 1);
    let hi = hi.min(n - 1);
    let frac = h - lo as f64;
    Some(sorted[lo] as f64 + frac * (sorted[hi] as f64 - sorted[lo] as f64))
}

/// 最近秩分位（nearest-rank，ceil）。输入必须已升序排序；空样本返回 None。
///
/// rank = ceil(p/100 * n)，clamp 到 [1,n]，返回第 rank 个（1 基）样本。
pub fn quantile_nearest_rank(sorted: &[u64], p: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let n = sorted.len();
    let rank = ((p / 100.0) * n as f64).ceil() as usize;
    let rank = rank.clamp(1, n);
    Some(sorted[rank - 1])
}

/// 一组原始时延样本（纳秒），预热与正式样本分开标记。
pub struct SampleSet {
    /// 工作负载/指标类别。
    pub category: String,
    /// 时间单位（显式登记）。
    pub unit: &'static str,
    /// 预热样本（不计入分位）。
    pub warmup: Vec<u64>,
    /// 正式原始样本（全部保留）。
    pub samples: Vec<u64>,
}

impl SampleSet {
    /// 新建空样本集。
    pub fn new(category: &str) -> Self {
        Self {
            category: category.to_string(),
            unit: "nanoseconds",
            warmup: Vec::new(),
            samples: Vec::new(),
        }
    }
    /// 记录一个正式样本。
    pub fn record(&mut self, nanos: u64) {
        self.samples.push(nanos);
    }
    /// 记录一个预热样本。
    pub fn record_warmup(&mut self, nanos: u64) {
        self.warmup.push(nanos);
    }
    /// 升序排序后的正式样本副本。
    pub fn sorted(&self) -> Vec<u64> {
        let mut s = self.samples.clone();
        s.sort_unstable();
        s
    }
    /// 计算分位摘要。
    pub fn summarize(&self) -> Summary {
        let sorted = self.sorted();
        let count = sorted.len();
        let sum: u128 = sorted.iter().map(|v| *v as u128).sum();
        let mean = if count == 0 {
            0.0
        } else {
            sum as f64 / count as f64
        };
        Summary {
            category: self.category.clone(),
            unit: self.unit,
            count,
            warmup_count: self.warmup.len(),
            p50: quantile_linear(&sorted, 50.0),
            p95: quantile_linear(&sorted, 95.0),
            p99: quantile_linear(&sorted, 99.0),
            p50_nearest_rank: quantile_nearest_rank(&sorted, 50.0),
            p95_nearest_rank: quantile_nearest_rank(&sorted, 95.0),
            p99_nearest_rank: quantile_nearest_rank(&sorted, 99.0),
            min: sorted.first().copied(),
            max: sorted.last().copied(),
            mean,
            algorithm: QUANTILE_ALGORITHM.to_string(),
        }
    }
}

/// 分位摘要（含原始样本量与算法）。
#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    /// 类别。
    pub category: String,
    /// 单位。
    pub unit: &'static str,
    /// 正式样本量。
    pub count: usize,
    /// 预热样本量。
    pub warmup_count: usize,
    /// P50（线性插值）。
    pub p50: Option<f64>,
    /// P95（线性插值）。
    pub p95: Option<f64>,
    /// P99（线性插值）。
    pub p99: Option<f64>,
    /// P50（最近秩）。
    pub p50_nearest_rank: Option<u64>,
    /// P95（最近秩）。
    pub p95_nearest_rank: Option<u64>,
    /// P99（最近秩）。
    pub p99_nearest_rank: Option<u64>,
    /// 最小值。
    pub min: Option<u64>,
    /// 最大值。
    pub max: Option<u64>,
    /// 均值。
    pub mean: f64,
    /// 分位算法说明。
    pub algorithm: String,
}

/// 单调时钟计时器。
pub struct Timer {
    start: Instant,
}

impl Timer {
    /// 开始计时。
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
        }
    }
    /// 经过纳秒（饱和转换）。
    pub fn elapsed_nanos(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// 一条性能核对结论（正确性前置，不设性能阈值）。
#[derive(Clone, Debug, Serialize)]
pub struct PerfCheck {
    /// 类别。
    pub category: String,
    /// 是否满足。
    pub passed: bool,
    /// 说明。
    pub detail: String,
}

/// 一个工作负载的性能报告。
#[derive(Clone, Debug, Serialize)]
pub struct WorkloadReport {
    /// 工作负载名。
    pub name: String,
    /// 负载描述（输入长度/调用数/历史规模等）。
    pub description: String,
    /// 事实提交时延摘要。
    pub commit_latency: Summary,
    /// 吞吐（事实/秒）。
    pub throughput_facts_per_sec: f64,
    /// 提交事实总数。
    pub total_facts: u64,
    /// 提交批次数。
    pub commit_count: u64,
    /// 工作负载墙钟纳秒。
    pub wall_nanos: u64,
    /// 正确性前置核对。
    pub checks: Vec<PerfCheck>,
    /// 全部原始提交时延样本（纳秒）。
    pub raw_commit_samples: Vec<u64>,
}

/// 性能测量报告（环境＋样本＋分位算法＋原始记录）。
#[derive(Clone, Debug, Serialize)]
pub struct PerfReport {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 环境描述。
    pub environment: Environment,
    /// 分位算法说明。
    pub quantile_algorithm: String,
    /// 工作负载报告。
    pub workloads: Vec<WorkloadReport>,
    /// 局限与说明（不设未测量阈值）。
    pub notes: Vec<String>,
}

/// 测量环境记录。
#[derive(Clone, Debug, Serialize)]
pub struct Environment {
    /// 操作系统。
    pub os: String,
    /// 处理器架构。
    pub arch: String,
    /// 可用并行度。
    pub available_parallelism: usize,
    /// 构建配置。
    pub build_profile: String,
    /// 夹具/契约版本说明。
    pub fixture_version: String,
}

impl Environment {
    /// 采集当前环境。
    pub fn capture() -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            available_parallelism: std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            build_profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
            .to_string(),
            fixture_version: "agent_kernel.perf.candidate.v1".to_string(),
        }
    }
}

/// 计时/计数 RunStore 包装：测量事实提交时延、吞吐，并验证增量不写 RunStore。
///
/// 全部写读委托内层引擎；commit 额外记录单调时延样本与批次/事实计数。
pub struct TimingStore<S> {
    inner: Arc<S>,
    commit_count: AtomicU64,
    fact_count: AtomicU64,
    commit_samples: Mutex<Vec<u64>>,
}

impl<S> TimingStore<S> {
    /// 包装一个存储引擎。
    pub fn new(inner: Arc<S>) -> Self {
        Self {
            inner,
            commit_count: AtomicU64::new(0),
            fact_count: AtomicU64::new(0),
            commit_samples: Mutex::new(Vec::new()),
        }
    }
    /// 提交批次数。
    pub fn commit_count(&self) -> u64 {
        self.commit_count.load(Ordering::SeqCst)
    }
    /// 提交事实总数。
    pub fn fact_count(&self) -> u64 {
        self.fact_count.load(Ordering::SeqCst)
    }
    /// 原始提交时延样本副本。
    pub fn commit_samples(&self) -> Vec<u64> {
        self.commit_samples.lock().expect("samples lock").clone()
    }
    /// 内层引擎句柄。
    pub fn inner(&self) -> Arc<S> {
        self.inner.clone()
    }
}

impl<S> RunStore for TimingStore<S>
where
    S: RunStore + ExecutionGrantMirrorWriter + Send + Sync + 'static,
{
    fn admit<'a>(&'a self, request: AdmitRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        self.inner.admit(request)
    }
    fn resume<'a>(&'a self, request: ResumeRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        self.inner.resume(request)
    }
    fn load<'a>(&'a self, request: LoadRun) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        self.inner.load(request)
    }
    fn history<'a>(
        &'a self,
        query: HistoryQuery,
    ) -> BoxFuture<'a, Result<HistoryPage, KernelError>> {
        self.inner.history(query)
    }
    fn commit<'a>(
        &'a self,
        request: CommitFacts,
    ) -> BoxFuture<'a, Result<CommitReceipt, KernelError>> {
        Box::pin(async move {
            let timer = Timer::start();
            let result = self.inner.commit(request).await;
            let nanos = timer.elapsed_nanos();
            if let Ok(receipt) = &result {
                self.commit_count.fetch_add(1, Ordering::SeqCst);
                self.fact_count
                    .fetch_add(receipt.fact_ids.len() as u64, Ordering::SeqCst);
                self.commit_samples
                    .lock()
                    .expect("samples lock")
                    .push(nanos);
            }
            result
        })
    }
    fn open_execution_gate<'a>(
        &'a self,
        request: OpenExecutionGate,
    ) -> BoxFuture<'a, Result<ExecutionPermit, KernelError>> {
        self.inner.open_execution_gate(request)
    }
    fn assert_pre_send_barrier<'a>(
        &'a self,
        request: BarrierRequest,
    ) -> BoxFuture<'a, Result<BarrierReceipt, KernelError>> {
        self.inner.assert_pre_send_barrier(request)
    }
    fn scan_recovery<'a>(
        &'a self,
        request: RecoveryScan,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        self.inner.scan_recovery(request)
    }
    fn scan_publishable<'a>(
        &'a self,
        request: PublishScan,
    ) -> BoxFuture<'a, Result<PublishBatch, KernelError>> {
        self.inner.scan_publishable(request)
    }
}

impl<S> ExecutionGrantMirrorWriter for TimingStore<S>
where
    S: RunStore + ExecutionGrantMirrorWriter + Send + Sync + 'static,
{
    fn apply<'a>(
        &'a self,
        request: GrantMirrorWrite,
    ) -> BoxFuture<'a, Result<GrantMirrorReceipt, KernelError>> {
        self.inner.apply(request)
    }
}

/// 把性能报告写入被忽略的 {root}/tmp/pr10/，返回文件路径。
pub fn write_perf_report(report: &PerfReport) -> PathBuf {
    let dir = super::conformance::workspace_root()
        .join("tmp")
        .join("pr10");
    std::fs::create_dir_all(&dir).expect("create report dir");
    let path = dir.join(format!(
        "performance-report-{}.json",
        super::conformance::report_unique_suffix()
    ));
    let text = serde_json::to_string_pretty(report).expect("serialize perf report");
    std::fs::write(&path, text).expect("write perf report");
    path
}
