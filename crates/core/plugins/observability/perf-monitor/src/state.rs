//! 状态机：启停采样器、门控埋点、status 快照与查询转发。
//! 行为基线见 old_perf.md §1.5 与 §9：enable 幂等并立即采样一次；disable 幂等、
//! 重置 CPU 基准（基准随采样任务消亡）、不清环形缓冲；禁用期间埋点直接丢弃。

use crate::config::PerfConfig;
use crate::events::{PerfEvent, build_sample, now_ms};
use crate::jsonl::JsonlWriter;
use crate::ring::RingBuffer;
use crate::sampler::{SampleData, start as start_sampler};
use crate::{hotspots, timeline};
use core_wire::responses::perf::{PerfRecentSample, PerfStatusResponse};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::watch;

#[cfg(test)]
#[path = "../tests/unit/state/tests.rs"]
mod tests;

/// JSONL 写失败诊断日志的目标。
const LOG_TARGET: &str = "codeagent_perf_monitor";

/// perf 监控的运行时状态：一个插件代次一份。
pub(crate) struct PerfState {
    enabled: AtomicBool,
    config: PerfConfig,
    ring: Mutex<RingBuffer>,
    jsonl: Option<JsonlWriter>,
    /// 采样与清理任务的控制：停止信号与句柄。`None` 表示未运行。
    tasks: Mutex<Option<RunningTasks>>,
}

struct RunningTasks {
    stop: watch::Sender<bool>,
    sampler: tokio::task::JoinHandle<()>,
    cleanup: tokio::task::JoinHandle<()>,
}

impl PerfState {
    /// 以激活时读取的配置构建状态；门控初值来自环境变量。
    pub(crate) fn new(config: PerfConfig) -> Arc<Self> {
        let jsonl = config
            .log_path
            .clone()
            .map(|path| JsonlWriter::new(path, config.max_file_bytes));
        let ring = RingBuffer::new(config.max_ring_events);
        let enabled = AtomicBool::new(config.enabled);
        Arc::new(Self {
            enabled,
            ring: Mutex::new(ring),
            jsonl,
            config,
            tasks: Mutex::new(None),
        })
    }

    /// 监控当前是否启用（环境变量初值或运行时覆写）。
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 开启监控：置门并启动采样器（幂等；已运行时不重复启动、不重复立即采样）。
    pub(crate) fn enable(self: &Arc<Self>) {
        self.enabled.store(true, Ordering::Relaxed);
        self.start_tasks_if_absent();
    }

    /// 关闭监控：清除门并停止采样器与清理任务；CPU 基准随任务消亡而重置；
    /// 不清除环形缓冲（历史可查）。
    pub(crate) fn disable(&self) {
        self.enabled.store(false, Ordering::Relaxed);
        let tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(tasks) = tasks {
            let _ = tasks.stop.send(true);
            tasks.sampler.abort();
            tasks.cleanup.abort();
        }
    }

    fn start_tasks_if_absent(self: &Arc<Self>) {
        let mut guard = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            return;
        }
        let (stop, stop_receiver) = watch::channel(false);
        let emit: Arc<dyn Fn(SampleData) + Send + Sync> = {
            let state = Arc::clone(self);
            Arc::new(move |data: SampleData| state.record_sample(data))
        };
        let sampler = start_sampler(
            self.config.sample_interval.max(Duration::from_millis(1)),
            emit,
            stop_receiver.clone(),
        );
        let cleanup = match self.jsonl.as_ref() {
            Some(jsonl) => jsonl.start_cleanup(stop_receiver.clone()),
            // 无 JSONL 时放一个只等停止信号的任务占位，保证句柄与停止语义一致。
            None => tokio::spawn(async move {
                let mut stop = stop_receiver;
                let _ = stop.changed().await;
            }),
        };
        *guard = Some(RunningTasks {
            stop,
            sampler,
            cleanup,
        });
    }

    /// 采样回调：构 sample 事件并按门写入。
    fn record_sample(&self, data: SampleData) {
        let event = build_sample(now_ms(), pid(), data.rss_bytes, data.cpu_pct);
        self.record(event);
    }

    /// 门控写入：禁用时丢弃；启用时进环形缓冲与 JSONL（写失败只记固定句诊断）。
    fn record(&self, event: PerfEvent) {
        if !self.is_enabled() {
            return;
        }
        self.ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event.clone());
        if let Some(jsonl) = &self.jsonl
            && let Err(_error) = jsonl.append(&event)
        {
            // 写盘失败不影响缓冲与业务；不写路径或错误值。
            tracing::warn!(target: LOG_TARGET, "perf JSONL append failed");
        }
    }

    /// 缓冲快照（时间正序）。
    pub(crate) fn snapshot(&self) -> Vec<PerfEvent> {
        self.ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot()
    }

    /// status 快照：门、间隔、日志路径与大小、缓冲数与第一条 sample（旧 quirk：取最旧）。
    pub(crate) fn status(&self) -> PerfStatusResponse {
        let events = self.snapshot();
        let recent_sample = events.iter().find_map(|event| match event {
            PerfEvent::Sample(sample) => Some(PerfRecentSample {
                ts: sample.ts,
                rss: sample.rss,
                heap_used: sample.heap_used,
                heap_total: sample.heap_total,
                cpu_pct: sample.cpu_pct,
                event_loop_lag_ms: sample.event_loop_lag_ms,
            }),
            _ => None,
        });
        let log_size_bytes = self
            .jsonl
            .as_ref()
            .map(|jsonl| jsonl.size_bytes())
            .unwrap_or(0);
        PerfStatusResponse {
            enabled: self.is_enabled(),
            sample_interval_ms: self.config.sample_interval.as_millis() as f64,
            log_path: self
                .config
                .log_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            log_size_bytes: log_size_bytes as f64,
            buffered_events: events.len() as f64,
            recent_sample,
        }
    }

    /// timeline 查询。
    pub(crate) fn timeline_query(
        &self,
        last: Option<&str>,
        limit: Option<i64>,
    ) -> core_wire::responses::perf::PerfTimelineResponse {
        timeline::query_timeline(&self.snapshot(), last, limit, now_ms())
    }

    /// hotspots 查询。
    pub(crate) fn hotspots_query(
        &self,
        last: Option<&str>,
        limit: Option<i64>,
    ) -> core_wire::responses::perf::PerfHotspotsResponse {
        hotspots::query_hotspots(&self.snapshot(), last, limit, now_ms())
    }
}

/// 当前进程 ID。
fn pid() -> u32 {
    std::process::id()
}
