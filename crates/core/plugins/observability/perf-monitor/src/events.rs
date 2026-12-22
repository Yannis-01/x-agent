//! 事件构造：把采样值与记录参数转换为线上 `PerfEvent` 变体。
//! 字段口径见 old_perf.md §2：heap 四字段填 0，eventLoopLagMs 省略，sample 的 module 固定 process。

use core_wire::responses::perf::{
    PerfEventCounter, PerfEventCounterType, PerfEventMark, PerfEventMarkDetailValue,
    PerfEventMarkType, PerfEventSample, PerfEventSampleType, PerfEventSpan,
    PerfEventSpanDetailValue, PerfEventSpanType,
};
pub(crate) use core_wire::responses::perf::PerfEvent;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "../tests/unit/events/tests.rs"]
mod tests;

/// sample 事件的固定模块名（对齐旧系统）。
const PROCESS_MODULE: &str = "process";

/// 当前时刻的毫秒时间戳（`Date.now()` 等价）。
pub(crate) fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or_default()
}

/// 构造 sample 事件：RSS 与 CPU 百分比为实测值，heap 四字段固定 0，事件循环延迟省略。
pub(crate) fn build_sample(ts_ms: f64, pid: u32, rss_bytes: u64, cpu_pct: u64) -> PerfEvent {
    PerfEvent::Sample(PerfEventSample {
        ts: ts_ms,
        session_id: None,
        pid: f64::from(pid),
        module: PROCESS_MODULE.to_string(),
        field_type: PerfEventSampleType::Sample,
        rss: rss_bytes as f64,
        heap_used: 0.0,
        heap_total: 0.0,
        external: 0.0,
        array_buffers: 0.0,
        cpu_pct: cpu_pct as f64,
        event_loop_lag_ms: None,
    })
}
