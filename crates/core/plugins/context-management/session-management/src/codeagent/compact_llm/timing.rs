//! 压缩计时埋点：进程级有界环形缓冲，记录每个子步骤与整体区间。
//!
//! 记录只用于诊断面读取，不参与压缩结果；容量固定，避免长会话无限增长。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use context_management_contracts::context_management::session_management::compact::{
    CompactStrategy, CompactTrigger,
};

/// 环形缓冲缺省容量（设计：500 条）。
pub const DEFAULT_CAPACITY: usize = 500;

/// 单条计时记录：步骤或整体区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactTimingRecord {
    pub operation_id: String,
    pub strategy: String,
    pub trigger: String,
    pub step: String,
    pub kind: String,
    pub duration_ms: u64,
    pub timestamp_ms: u64,
    pub ok: bool,
}

impl CompactTimingRecord {
    /// 整体区间记录使用固定步骤名 `total`。
    pub fn is_total(&self) -> bool {
        self.kind == "total"
    }
}

/// 单次压缩的计时句柄；`end` 之前累计步骤状态。
pub struct CompactTimingHandle {
    operation_id: String,
    strategy: CompactStrategy,
    trigger: CompactTrigger,
    started: Instant,
    ok: bool,
}

/// 进程级压缩计时缓冲。
pub struct CompactTiming {
    capacity: usize,
    records: Mutex<VecDeque<CompactTimingRecord>>,
}

impl Default for CompactTiming {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }
}

impl CompactTiming {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            records: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
        }
    }

    /// 开始一次压缩计时。
    pub fn start(&self, strategy: CompactStrategy, trigger: CompactTrigger) -> CompactTimingHandle {
        CompactTimingHandle {
            operation_id: uuid::Uuid::new_v4().to_string(),
            strategy,
            trigger,
            started: Instant::now(),
            ok: true,
        }
    }

    /// 记录单个子步骤；任一步失败会把整体区间标记为失败。
    pub fn record_step(
        &self,
        handle: &mut CompactTimingHandle,
        step: &str,
        duration_ms: u64,
        ok: bool,
    ) {
        handle.ok &= ok;
        self.push(CompactTimingRecord {
            operation_id: handle.operation_id.clone(),
            strategy: format!("{:?}", handle.strategy),
            trigger: format!("{:?}", handle.trigger),
            step: step.to_owned(),
            kind: "step".to_owned(),
            duration_ms,
            timestamp_ms: now_ms(),
            ok,
        });
    }

    /// 结束一次压缩计时并写入整体区间记录。
    pub fn end(&self, handle: CompactTimingHandle) {
        self.push(CompactTimingRecord {
            operation_id: handle.operation_id,
            strategy: format!("{:?}", handle.strategy),
            trigger: format!("{:?}", handle.trigger),
            step: "total".to_owned(),
            kind: "total".to_owned(),
            duration_ms: handle.started.elapsed().as_millis() as u64,
            timestamp_ms: now_ms(),
            ok: handle.ok,
        });
    }

    /// 诊断面读取最近记录（按写入顺序）。
    pub fn recent_records(&self) -> Vec<CompactTimingRecord> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn push(&self, record: CompactTimingRecord) {
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if records.len() == self.capacity {
            records.pop_front();
        }
        records.push_back(record);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}
