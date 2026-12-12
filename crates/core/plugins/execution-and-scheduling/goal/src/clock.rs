//! goal 取“现在”的途径。
//!
//! goal 在两处用到当前时刻：写入目标时填写 `created_at`、`updated_at`，评估时填写
//! `latest_evaluation.evaluated_at`。这些都经过 [`Clock`]，生产代码用系统时钟，测试用可以
//! 推进的假时钟。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// 取当前时刻。
pub trait Clock: Send + Sync {
    /// 当前时间，自 Unix 纪元起的毫秒数。
    fn now_ms(&self) -> u64;
}

/// 系统时钟。
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        // 系统时钟早于 Unix 纪元时按 0 计：目标的时间戳只需单调可用，不需要在这种异常下报错。
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64)
    }
}

/// 生产代码使用的时钟：系统时钟。
pub fn system_clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}
