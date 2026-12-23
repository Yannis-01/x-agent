//! 采样器：立即采样一次再按周期采样，CPU 百分比按相邻两次读数的增量计算。
//! D10：`start` 只由 enable 调用；环境变量只置门，不自动启动。
//! 采样任务持停止信号与周期选择；不阻止进程退出（调用方丢弃句柄即由运行时回收）。

use crate::platform::read_self;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../tests/unit/sampler/tests.rs"]
mod tests;

/// 一次采样产出的数据：RSS 与 CPU 百分比。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SampleData {
    /// 常驻内存（字节）。
    pub rss_bytes: u64,
    /// CPU 使用率（0–100，向下取整；首次采样为 0）。
    pub cpu_pct: u64,
}

/// 计算相邻两次读数之间的 CPU 百分比：无基准为 0，向下取整，上限 100。
pub(crate) fn cpu_pct(prev: Option<(Duration, Instant)>, now: (Duration, Instant)) -> u64 {
    let Some((prev_cpu, prev_wall)) = prev else {
        return 0;
    };
    let (now_cpu, now_wall) = now;
    let wall = now_wall.saturating_duration_since(prev_wall);
    if wall.is_zero() || now_cpu <= prev_cpu {
        return 0;
    }
    let cpu = now_cpu - prev_cpu;
    let ratio = cpu.as_secs_f64() / wall.as_secs_f64();
    (ratio * 100.0).floor().min(100.0) as u64
}

/// 启动采样任务：立即采样一次（首条 CPU 百分比为 0），再按 `interval` 周期采样。
/// 返回任务句柄；停止信号置位或发送端丢弃时任务自行结束，等待不阻塞进程退出。
/// RSS 读取失败时跳过该次事件，不产出失真数据。
pub(crate) fn start(
    interval: Duration,
    emit: Arc<dyn Fn(SampleData) + Send + Sync>,
    stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut stop = stop;
        // `interval` 的首个刻度立即完成，对应旧系统 enable 时的立即采样。
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut basis: Option<(Duration, Instant)> = None;
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                changed = stop.changed() => {
                    // 发送端丢弃（Err）也视为停止。
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                }
            }
            let sample = read_self();
            let Some(rss) = sample.rss_bytes else {
                continue;
            };
            let wall = Instant::now();
            let pct = cpu_pct(basis, (sample.cpu_time.unwrap_or_default(), wall));
            if let Some(cpu) = sample.cpu_time {
                basis = Some((cpu, wall));
            }
            emit(SampleData {
                rss_bytes: rss,
                cpu_pct: pct,
            });
        }
    })
}
