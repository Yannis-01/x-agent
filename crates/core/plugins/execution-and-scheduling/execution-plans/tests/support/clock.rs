//! goal 测试的可控时钟：时间只在用例推进时前进。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codeagent_plugin_execution_plans::goal::clock::Clock;

/// 测试用时钟：从 Unix 纪元起 0 毫秒开始，[`FakeClock::advance`] 让它前进给定的秒数。
///
/// 克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct FakeClock {
    now_ms: Arc<AtomicU64>,
}

impl FakeClock {
    /// 构造一个从 0 开始的时钟。
    pub fn new() -> Self {
        Self::default()
    }

    /// 把时钟推进 `seconds` 秒。
    pub fn advance(&self, seconds: u64) {
        self.now_ms.fetch_add(seconds * 1_000, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}
