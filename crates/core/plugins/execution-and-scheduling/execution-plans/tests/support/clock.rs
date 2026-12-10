//! goal 测试的可控时钟：时间只在用例推进时前进。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codeagent_plugin_execution_plans::goal::clock::Clock;

/// 测试用时钟：从给定的时刻开始（默认是 Unix 纪元起 0 毫秒），[`FakeClock::advance`] 让它
/// 前进给定的秒数。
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

    /// 构造一个从 `now_ms` 开始的时钟。用来表达“被测对象启动时时钟已经走到了某个时刻”。
    pub fn starting_at(now_ms: u64) -> Self {
        Self {
            now_ms: Arc::new(AtomicU64::new(now_ms)),
        }
    }

    /// 把时钟推进 `seconds` 秒。
    pub fn advance(&self, seconds: u64) {
        self.now_ms.fetch_add(seconds * 1_000, Ordering::SeqCst);
    }

    /// 当前时刻（毫秒）。
    pub fn now_ms(&self) -> u64 {
        Clock::now_ms(self)
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}
