//! 同步 Wasmtime 与异步探测期限共享一份执行阶段。

use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Instant,
};

const WAITING: u8 = 0;
const RUNNING: u8 = 1;
const FINISHED: u8 = 2;
const TIMED_OUT: u8 = 3;
const EXPIRED_BEFORE_GUEST: u8 = 4;

/// 一个合成调用持有独立标记。阶段在获得 Store 额度后、实例化来宾之前推进。
#[derive(Clone, Default)]
pub struct WasiProbeExecution(Arc<AtomicU8>);

impl WasiProbeExecution {
    pub(super) fn begin(&self, deadline: Instant) -> bool {
        Instant::now() < deadline
            && self
                .0
                .compare_exchange(WAITING, RUNNING, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }

    pub(super) fn finish(&self, deadline: Instant) {
        let end = if Instant::now() >= deadline {
            TIMED_OUT
        } else {
            FINISHED
        };
        let _ = self
            .0
            .compare_exchange(RUNNING, end, Ordering::AcqRel, Ordering::Acquire);
    }

    /// 结束超时探测，阻止尚未启动的阻塞任务进入来宾。返回已实际执行且达到期限的事实。
    pub fn expire(&self) -> bool {
        let prior = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |step| match step {
                WAITING => Some(EXPIRED_BEFORE_GUEST),
                RUNNING => Some(TIMED_OUT),
                _ => None,
            })
            .unwrap_or_else(|step| step);
        matches!(prior, RUNNING | TIMED_OUT)
    }
}
