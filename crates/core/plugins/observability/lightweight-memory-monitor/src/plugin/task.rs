//! 采样任务：定时采集循环、边界点采集与退役等待。
//! 周期采集与边界点采集都在 blocking pool 中执行，不占用异步工作线程。

use crate::collector::MemoryCollector;
use crate::store::{MemorySampleStore, SampleWriter, SamplingStatus};
use lightweight_memory_monitor_contracts::{LifecycleSample, LifecycleTrigger};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::time::MissedTickBehavior;

/// 停用采样前允许的 panic 次数：第一次 panic 后重建采样，再次 panic 后停用。
const PANICS_BEFORE_DISABLE: u8 = 2;

/// 采样循环的结束原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoopExit {
    /// 采样被停止，例如所在代次退役。
    Stopped,
    /// 周期采集重复 panic，采样被停用。
    Disabled,
}

/// 运行采样循环：每个采样周期采集一次并写入存储，`stop` 完成后退出。
/// 周期采集 panic 时重建一次；再次 panic 则停用采样并记录一条错误日志。
pub(crate) async fn run_sampling_loop<S>(
    collector: Arc<MemoryCollector>,
    writer: SampleWriter,
    interval: Duration,
    stop: S,
) -> LoopExit
where
    S: Future<Output = ()>,
{
    let mut stop = std::pin::pin!(stop);
    writer.set_status(SamplingStatus::Active);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // tokio 的第一个 tick 立即完成；启动边界点刚刚采集过，跳过它。
    ticker.tick().await;
    let mut panics = 0_u8;
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = ticker.tick() => {}
        }
        let collected = {
            let collector = Arc::clone(&collector);
            tokio::task::spawn_blocking(move || collector.collect()).await
        };
        match collected {
            Ok(sample) => writer.push_periodic(sample),
            Err(error) if error.is_panic() => {
                panics = panics.saturating_add(1);
                if panics >= PANICS_BEFORE_DISABLE {
                    tracing::error!(
                        target: "codeagent_observability",
                        "memory_sampling_disabled_after_repeated_panic"
                    );
                    writer.set_status(SamplingStatus::Disabled);
                    return LoopExit::Disabled;
                }
            }
            // The blocking pool is shutting down; nothing more can be collected.
            Err(_) => break,
        }
    }
    writer.set_status(SamplingStatus::Inactive);
    LoopExit::Stopped
}

/// 在 blocking pool 中采集一次边界点；采集 panic 或被取消时该边界点缺席。
pub(crate) async fn collect_boundary(
    collector: &Arc<MemoryCollector>,
    trigger: LifecycleTrigger,
) -> Option<LifecycleSample> {
    let collector = Arc::clone(collector);
    tokio::task::spawn_blocking(move || collector.collect_lifecycle(trigger))
        .await
        .ok()
}

/// 退役时等待退出边界点被导出回调读取一次，上限为 `limit`。
/// 本代次从未发生过导出读取时不等待并返回假；超时也返回假，边界点不补发。
pub(crate) async fn wait_for_export(store: &MemorySampleStore, limit: Duration) -> bool {
    if !store.is_collected() {
        return false;
    }
    tokio::time::timeout(limit, store.wait_shutdown_exported())
        .await
        .is_ok()
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/task/tests.rs"]
mod tests;
